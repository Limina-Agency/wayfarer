//! Large matrices: rows against pairwise cells on random grids, the cut-off
//! (`RouteMatrixRequest::max_duration_s`, `max_distance_m`) against the
//! matrix without it, and cells handed over block by block
//! (`RoutingEngine::matrix_for_each`) against one result.

use super::column_walks::turn_potential_engine;
use super::sar_stage0::randomly_restricted_grid;
use super::*;
use crate::matrix::{MatrixMode, test_mode};
use crate::{RouteMatrixCell, RouteMatrixCellStatus, RouteMatrixRequest, RouteMatrixResult};

/// xorshift64, as the other random tests draw.
struct Draw(u64);

impl Draw {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

const SIDE: usize = 8;
const STEP: f64 = 0.0012;

/// An 8x8 grid with jittered nodes, random road classes, one-way streets,
/// footways and destination-only streets (pockets for the strict pass).
fn random_grid(seed: u64) -> RoadGraph {
    let mut draw = Draw(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut position = vec![(0.0, 0.0); SIDE * SIDE];
    for row in 0..SIDE {
        for col in 0..SIDE {
            position[row * SIDE + col] = (
                row as f64 * STEP + (draw.unit() - 0.5) * STEP * 0.4,
                col as f64 * STEP + (draw.unit() - 0.5) * STEP * 0.4,
            );
        }
    }
    let node = |row: usize, col: usize| 5_000 + (row * SIDE + col) as i64;
    let mut builder = RoadGraphBuilder::new("large-matrix-grid");
    let mut way_id = 1;
    for row in 0..SIDE {
        for col in 0..SIDE {
            for (next_row, next_col) in [(row, col + 1), (row + 1, col)] {
                if next_row >= SIDE || next_col >= SIDE || draw.below(10) == 0 {
                    continue;
                }
                let road_type = match draw.below(8) {
                    0 => RoadType::Primary,
                    1 => RoadType::Secondary,
                    2 => RoadType::Path,
                    _ => RoadType::Residential,
                };
                let access = match draw.below(9) {
                    0 => DirectionalAccess::Forward,
                    1 => DirectionalAccess::Backward,
                    _ => DirectionalAccess::Both,
                };
                let mut street = way(
                    way_id,
                    position[row * SIDE + col],
                    position[next_row * SIDE + next_col],
                    node(row, col),
                    node(next_row, next_col),
                    road_type,
                    access,
                );
                street.is_destination_only =
                    road_type == RoadType::Residential && draw.below(7) == 0;
                builder.push_way(street);
                way_id += 1;
            }
        }
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

/// `count` random points over the grid (some off every road).
fn random_points(draw: &mut Draw, count: usize, span: f64) -> Vec<GeoPoint> {
    (0..count)
        .map(|_| GeoPoint::new(draw.unit() * span, draw.unit() * span))
        .collect()
}

fn request(
    sources: &[GeoPoint],
    targets: &[GeoPoint],
    profile: MobilityProfile,
) -> RouteMatrixRequest {
    let mut request = RouteMatrixRequest::new(sources.to_vec(), targets.to_vec(), profile);
    request.options.max_correlation_distance_m = 60;
    request
}

fn in_mode(mode: MatrixMode, run: impl FnOnce() -> RouteMatrixResult) -> RouteMatrixResult {
    test_mode::set(Some(mode));
    let result = run();
    test_mode::set(None);
    result
}

fn edge_ids(graph: &RoadGraph) -> Vec<u64> {
    let edges = graph.graph.edge_references();
    edges.map(|edge| edge.weight().edge_id).collect()
}

/// `request`'s cells from the turn CCH's many-to-many, as far as it stands
/// for them.
fn on_turns(engine: &RoutingEngine, mut request: RouteMatrixRequest) -> RouteMatrixResult {
    request.include_edge_ids = false;
    test_mode::set_turns(Some(true));
    let result = engine.matrix(request);
    test_mode::set_turns(None);
    result
}

/// Equal cells: the same status and reason, and costs, durations and
/// distances equal up to the engine's tie window (the halves of a
/// bidirectional search add up in another order than a row).
fn assert_same_cells(expected: &[RouteMatrixCell], actual: &[RouteMatrixCell], context: &str) {
    assert_eq!(expected.len(), actual.len(), "{context}");
    let close = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= 1e-7 * a.abs().max(1.0),
        (None, None) => true,
        _ => false,
    };
    for (expected, actual) in expected.iter().zip(actual) {
        let cell = (expected.source_index, expected.target_index);
        assert_eq!(
            (actual.source_index, actual.target_index),
            cell,
            "{context}"
        );
        assert_eq!(expected.status, actual.status, "{context} cell {cell:?}");
        assert_eq!(
            expected.failure_reason, actual.failure_reason,
            "{context} cell {cell:?}"
        );
        assert!(
            close(expected.cost, actual.cost),
            "{context} cell {cell:?}: cost {:?} vs {:?}",
            expected.cost,
            actual.cost
        );
        // Between paths of exactly equal cost the two searches may label
        // another first, with another duration and distance.
        if expected.edge_ids == actual.edge_ids || expected.edge_ids.is_empty() {
            assert!(
                close(expected.duration_s, actual.duration_s)
                    && close(expected.distance_m, actual.distance_m),
                "{context} cell {cell:?}: {expected:?} vs {actual:?}"
            );
        }
    }
}

/// The grids of the randomized tests: random ones, and the irregular grid
/// with random turn restrictions.
fn grids() -> Vec<(String, RoadGraph, f64)> {
    let mut grids = (1..=4)
        .map(|seed| {
            (
                format!("grid {seed}"),
                random_grid(seed),
                SIDE as f64 * STEP,
            )
        })
        .collect::<Vec<_>>();
    grids.push((
        "restricted grid".into(),
        randomly_restricted_grid(0x51ed_2701),
        0.0051,
    ));
    grids
}

/// Rows and pairwise cells give the same cells (and the reference's costs)
/// on random matrices, with and without edge ids.
#[test]
fn matrix_rows_equal_pairwise_cells_on_random_grids() {
    for (name, graph, span) in grids() {
        let dir = tempdir().unwrap();
        let reader = persist(&graph, &dir.path().join("grid.mrt"));
        let (oracle, compact) = engines(&reader);
        let mut draw = Draw(0x2545_f491_4f6c_dd1d ^ name.len() as u64);
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            let sources = random_points(&mut draw, 7, span);
            let targets = random_points(&mut draw, 23, span);
            let context = format!("{name} {profile:?}");
            let expected = oracle.matrix(request(&sources, &targets, profile));
            let pairwise = in_mode(MatrixMode::Pairwise, || {
                compact.matrix(request(&sources, &targets, profile))
            });
            assert_matrix_parity(&expected, &pairwise);
            for include_edge_ids in [true, false] {
                let rows = in_mode(MatrixMode::Rows, || {
                    let mut request = request(&sources, &targets, profile);
                    request.include_edge_ids = include_edge_ids;
                    compact.matrix(request)
                });
                assert_matrix_parity(&expected, &rows);
                assert_same_cells(
                    &pairwise.cells,
                    &rows.cells,
                    &format!("{context} edge ids {include_edge_ids}"),
                );
                if !include_edge_ids {
                    assert!(rows.cells.iter().all(|cell| cell.edge_ids.is_empty()));
                }
            }
        }
    }
}

/// Backward rows (one search per target) give the forward rows' cells to
/// the bit, and the reference's costs, on random matrices with more sources
/// than targets: points on one edge, one-way streets, turn restrictions,
/// with and without edge ids, and the SAR turn-restriction penalty.
#[test]
fn backward_rows_equal_forward_rows_on_random_grids() {
    use super::sar_stage0::sar_turn_restrictions;
    for (name, graph, span) in grids() {
        let dir = tempdir().unwrap();
        let reader = persist(&graph, &dir.path().join("grid.mrt"));
        let (oracle, compact) = engines(&reader);
        let mut draw = Draw(0x6a09_e667_f3bc_c909 ^ name.len() as u64);
        let cases = [
            (MobilityProfile::OnFoot, None),
            (MobilityProfile::Wheeled, None),
            (MobilityProfile::Wheeled, Some(45.0)),
        ];
        for (profile, penalty) in cases {
            let random = random_points(&mut draw, 31, span);
            let targets = random_points(&mut draw, 6, span);
            // Sources just behind and ahead of targets, on their edges.
            let mut sources = random.clone();
            for target in &targets[..3] {
                for offset in [-0.00004, 0.00004] {
                    sources.push(GeoPoint::new(target.lat + offset, target.lng + offset));
                }
            }
            let request = |sources: &[GeoPoint], include_edge_ids| {
                let mut request = request(sources, &targets, profile);
                request.include_edge_ids = include_edge_ids;
                request.options.sar = penalty.map(sar_turn_restrictions);
                request
            };
            // The reference has no SAR relaxations.
            if penalty.is_none() {
                assert_matrix_parity(
                    &oracle.matrix(request(&random, false)),
                    &in_mode(MatrixMode::Columns, || {
                        compact.matrix(request(&random, false))
                    }),
                );
            }
            for include_edge_ids in [true, false] {
                let context = format!("{name} {profile:?} {penalty:?} edge ids {include_edge_ids}");
                let rows = in_mode(MatrixMode::Rows, || {
                    compact.matrix(request(&sources, include_edge_ids))
                });
                let columns = in_mode(MatrixMode::Columns, || {
                    compact.matrix(request(&sources, include_edge_ids))
                });
                // Every cell taken as tied: the forward rows that break ties
                // search them all again.
                test_mode::set_all_tied(true);
                let retied = in_mode(MatrixMode::Columns, || {
                    compact.matrix(request(&sources, include_edge_ids))
                });
                test_mode::set_all_tied(false);
                assert_eq!(rows.source_expansion_count, columns.source_expansion_count);
                let mut reachable = 0;
                let cells = columns.cells.iter().zip(&retied.cells);
                for (row, (column, retied)) in rows.cells.iter().zip(cells) {
                    assert_eq!(retied, row, "{context} tied");
                    let cell = format!("{context} {} -> {}", row.source_index, row.target_index);
                    assert_eq!(
                        (row.source_index, row.target_index),
                        (column.source_index, column.target_index)
                    );
                    assert_eq!(row.status, column.status, "{cell}");
                    assert_eq!(row.failure_reason, column.failure_reason, "{cell}");
                    assert_eq!(row.edge_ids, column.edge_ids, "{cell}");
                    let bits = |cell: &RouteMatrixCell| {
                        [cell.cost, cell.duration_s, cell.distance_m]
                            .map(|value| value.map(f64::to_bits))
                    };
                    assert_eq!(bits(row), bits(column), "{cell}: {row:?} vs {column:?}");
                    reachable += usize::from(row.cost.is_some());
                }
                assert!(
                    reachable >= targets.len() * 4,
                    "{context}: {reachable} cells"
                );
            }
        }
    }
}

/// With a cut-off, every cell within it is the cell without it, and every
/// other cell is `beyond_limit` (unless across components or unsnapped),
/// in every mode (the turn CCH's many-to-many too), for limits in seconds, in
/// metres and both.
#[test]
fn matrix_cut_off_keeps_the_cells_within_it() {
    for (name, graph, span) in grids() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("grid.mrt");
        let reader = persist(&graph, &path);
        let (_, compact) = engines(&reader);
        let turns = turn_potential_engine(&reader, &path);
        let mut draw = Draw(0x9e37_79b9 ^ name.len() as u64);
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            let sources = random_points(&mut draw, 6, span);
            let targets = random_points(&mut draw, 21, span);
            let full = in_mode(MatrixMode::Pairwise, || {
                compact.matrix(request(&sources, &targets, profile))
            });
            let mut durations = full
                .cells
                .iter()
                .filter_map(|cell| cell.duration_s)
                .collect::<Vec<_>>();
            durations.sort_by(f64::total_cmp);
            let mut distances = full
                .cells
                .iter()
                .filter_map(|cell| cell.distance_m)
                .collect::<Vec<_>>();
            distances.sort_by(f64::total_cmp);
            if durations.is_empty() {
                continue;
            }
            // A hair over a cell's own: the ways to search add it up in
            // different orders.
            let at = |values: &[f64], share: f64| {
                values[(values.len() - 1) * share as usize / 4] * (1.0 + 1e-9)
            };
            let limits = [
                (Some(at(&durations, 1.0)), None),
                (Some(at(&durations, 2.0)), None),
                (None, Some(at(&distances, 1.0))),
                (Some(at(&durations, 3.0)), Some(at(&distances, 2.0))),
                (Some(0.0), None),
            ];
            for (max_duration_s, max_distance_m) in limits {
                for mode in [Some(MatrixMode::Pairwise), Some(MatrixMode::Rows), None] {
                    let context = format!(
                        "{name} {profile:?} {mode:?} limit {max_duration_s:?} s {max_distance_m:?} m"
                    );
                    let limited = || {
                        request(&sources, &targets, profile)
                            .with_max_duration_s(max_duration_s)
                            .with_max_distance_m(max_distance_m)
                    };
                    let limited = match mode {
                        Some(mode) => in_mode(mode, || compact.matrix(limited())),
                        None => on_turns(&turns, limited()),
                    };
                    let within = |cell: &RouteMatrixCell| {
                        cell.status == RouteMatrixCellStatus::Reachable
                            && max_duration_s.is_none_or(|max| cell.duration_s.unwrap() <= max)
                            && max_distance_m.is_none_or(|max| cell.distance_m.unwrap() <= max)
                    };
                    let expected = full
                        .cells
                        .iter()
                        .map(|cell| {
                            let keeps = within(cell)
                                || matches!(
                                    cell.status,
                                    RouteMatrixCellStatus::NoCandidate
                                        | RouteMatrixCellStatus::Failed
                                )
                                || cell.failure_reason.as_deref() == Some("disconnected");
                            if keeps {
                                cell.clone()
                            } else {
                                RouteMatrixCell {
                                    status: RouteMatrixCellStatus::Unreachable,
                                    distance_m: None,
                                    duration_s: None,
                                    cost: None,
                                    edge_ids: Vec::new(),
                                    failure_reason: Some(RouteMatrixCell::BEYOND_LIMIT.into()),
                                    ..cell.clone()
                                }
                            }
                        })
                        .collect::<Vec<_>>();
                    assert_same_cells(&expected, &limited.cells, &context);
                    for (expected, actual) in expected.iter().zip(&limited.cells) {
                        assert_eq!(
                            actual.beyond_limit(),
                            expected.failure_reason.as_deref()
                                == Some(RouteMatrixCell::BEYOND_LIMIT),
                            "{context}"
                        );
                    }
                }
            }
        }
    }
}

/// `matrix_for_each` hands over the cells `matrix` gives, in order, also
/// when the matrix is searched in several blocks of sources; a cancelled
/// request fails every cell.
#[test]
fn streamed_matrix_cells_are_the_matrix_cells() {
    let dir = tempdir().unwrap();
    let reader = persist(&random_grid(7), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let mut draw = Draw(0x0bad_cafe);
    let span = SIDE as f64 * STEP;
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let sources = random_points(&mut draw, 11, span);
        let targets = random_points(&mut draw, 9, span);
        let whole = compact.matrix(request(&sources, &targets, profile));
        for block_cells in [None, Some(9), Some(20), Some(1)] {
            test_mode::set_block_cells(block_cells);
            let mut streamed = Vec::new();
            let summary = compact.matrix_for_each(request(&sources, &targets, profile), |cell| {
                streamed.push(cell)
            });
            let blocked = compact.matrix(request(&sources, &targets, profile));
            test_mode::set_block_cells(None);
            let context = format!("{profile:?} blocks of {block_cells:?} cells");
            assert_eq!(summary.error, None, "{context}");
            assert_eq!(
                (summary.source_count, summary.target_count),
                (11, 9),
                "{context}"
            );
            assert_same_cells(&whole.cells, &streamed, &context);
            assert_same_cells(&whole.cells, &blocked.cells, &context);
            if block_cells.is_none() {
                assert_eq!(whole.cells, streamed, "{context}");
                assert_eq!(summary.visited_edge_count, whole.visited_edge_count);
            }
        }
    }

    // Cancelled: every cell handed over, failed.
    let mut cancelled = request(
        &random_points(&mut draw, 4, span),
        &[GeoPoint::new(0.001, 0.001)],
        MobilityProfile::Wheeled,
    );
    let token = crate::CancelToken::new();
    token.cancel();
    cancelled.options.cancellation = crate::RouteCancellation::default().with_token(token);
    let mut cells = Vec::new();
    let summary = compact.matrix_for_each(cancelled, |cell| cells.push(cell));
    assert_eq!(cells.len(), 4);
    assert!(
        cells
            .iter()
            .all(|cell| cell.status == RouteMatrixCellStatus::Failed)
    );
    assert!(matches!(
        summary.error,
        Some(crate::RouteError::Cancelled { .. })
    ));
}

/// A row with a cut-off whose only way out is a road dearer than the row's
/// cost cap still finds the targets within it.
#[test]
fn a_cut_off_row_from_a_penalised_road_reaches_the_targets_within_it() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let targets = many_grid_targets();
    let edges = (graph.graph.edge_references())
        .map(|edge| ((edge.source(), edge.target()), edge.weight().edge_id))
        .collect::<std::collections::HashMap<_, _>>();
    let mut found = 0;
    for source in &grid_points() {
        let request = |blocked: &[u64]| {
            let mut request = request(&[*source], &targets, MobilityProfile::Wheeled);
            for edge in edges.values() {
                (request.options.edge_cost_multipliers).insert(*edge, 1_000.0);
            }
            request.options.blocked_edge_ids.extend(blocked);
            request
        };
        // One way along the source's road: the row starts with one label.
        let both = in_mode(MatrixMode::Pairwise, || compact.matrix(request(&[])));
        let Some(way) = both.cells.iter().find_map(|cell| cell.edge_ids.first()) else {
            continue;
        };
        let (from, to) = (edges.iter())
            .find_map(|(ends, edge)| (edge == way).then_some(*ends))
            .unwrap();
        let blocked = Vec::from_iter(edges.get(&(to, from)).copied());
        let full = in_mode(MatrixMode::Pairwise, || compact.matrix(request(&blocked)));
        let longest = (full.cells.iter())
            .filter_map(|cell| cell.duration_s)
            .fold(0.0, f64::max);
        let limited = in_mode(MatrixMode::Rows, || {
            compact.matrix(request(&blocked).with_max_duration_s(Some(longest * (1.0 + 1e-9))))
        });
        assert_same_cells(&full.cells, &limited.cells, &format!("{source:?}"));
        found += (limited.cells.iter())
            .filter(|cell| cell.status == RouteMatrixCellStatus::Reachable)
            .count();
    }
    assert!(found > targets.len(), "only {found} cells");
}

/// Matrices towards targets an earlier one searched give, to the bit, the
/// cells of an engine that has searched none, whatever else differs, and
/// other costs do not get the kept targets.
#[test]
fn matrices_to_kept_targets_are_unchanged() {
    for (name, graph, span) in grids() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("grid.mrt");
        let reader = persist(&graph, &path);
        let (_, compact) = engines(&reader);
        let kept = turn_potential_engine(&reader, &path);
        let mut draw = Draw(0x6b79_2d1f ^ name.len() as u64);
        let targets = random_points(&mut draw, 15, span);
        let blocked = edge_ids(&graph);
        let blocked = blocked[draw.below(blocked.len())];
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            assert_eq!(kept.package().memory_stats().matrix_target_bytes, 0);
            // More sources than are merged one by one, and fewer.
            for (round, count) in [3, 20, 5, 17].into_iter().enumerate() {
                let context = format!("{name} {profile:?} round {round}");
                let sources = random_points(&mut draw, count, span);
                // Some of the targets, in another order, and a new one.
                let mut towards = targets[round..].to_vec();
                towards.reverse();
                towards.extend(random_points(&mut draw, 1, span));
                let request = || {
                    let mut request = request(&sources, &towards, profile);
                    if round == 2 {
                        request.options.blocked_edge_ids.insert(blocked);
                    }
                    request
                };
                let fresh = on_turns(&turn_potential_engine(&reader, &path), request());
                let cells = on_turns(&kept, request()).cells;
                for (fresh, cell) in fresh.cells.iter().zip(&cells) {
                    assert_eq!(fresh, cell, "{context}");
                }
                let expected = in_mode(MatrixMode::Pairwise, || compact.matrix(request()));
                for (expected, actual) in expected.cells.iter().zip(&cells) {
                    assert_eq!(expected.status, actual.status, "{context}");
                    if let (Some(a), Some(b)) = (expected.cost, actual.cost) {
                        assert!((a - b).abs() <= 1e-9 * a.max(1.0), "{context}: {a} vs {b}");
                    }
                }
            }
            let stats = kept.package().memory_stats();
            assert!(stats.matrix_target_bytes > 0);
            assert!(stats.budgeted_bytes >= stats.matrix_target_bytes);
            // Over its memory budget, the package drops them.
            kept.package().set_memory_budget(Some(0));
            assert_eq!(kept.package().memory_stats().matrix_target_bytes, 0);
            kept.package().set_memory_budget(None);
        }
    }
}

/// Matrices build the turn metrics that pay for themselves, for stored
/// columns and for a request's own costs, with and without edge ids: they
/// give the cells they give without, and a package that allows no memory for
/// them, or is over its budget, keeps none.
#[test]
fn matrices_that_prepare_themselves_are_unchanged() {
    for (name, graph, span) in grids() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("grid.mrt");
        let options = PackageBuildOptions {
            cch_order: true,
            ..crate::test_support::test_options()
        };
        wayfarer_compiler::package_build::write_package(&graph, None, &file, &options).unwrap();
        let engine = |limit: usize| {
            let package = RoutingPackage::open(&file).unwrap();
            package.set_matrix_preparation_limit(limit);
            assert_eq!(package.matrix_preparation_limit(), limit);
            RoutingEngine::from_package(Arc::new(package))
        };
        let searched = engine(0);
        let prepared = engine(usize::MAX);
        let ends = (graph.graph.edge_references())
            .map(|edge| (edge.weight().edge_id, (edge.source(), edge.target())))
            .collect::<std::collections::HashMap<_, _>>();
        let turn_bytes = |engine: &RoutingEngine| engine.package().memory_stats().matrix_turn_bytes;
        let mut draw = Draw(0x2f0b_7a63 ^ name.len() as u64);
        let edges = edge_ids(&graph);
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            // A search from a point right on a junction may take the edge
            // that ends there for the one that starts there, at the same
            // cost, and count the wait at the junction.
            let on_a_junction = |point: &GeoPoint| {
                let policy = crate::CorrelationPolicy {
                    max_distance_m: 60,
                    ..Default::default()
                };
                (crate::correlator::Correlator::new(searched.route_graph_view()))
                    .candidates(*point, profile, &policy)
                    .unwrap()
                    .iter()
                    .any(|candidate| candidate.fraction_along_edge >= 1.0 - 1e-9)
            };
            let mut sources = random_points(&mut draw, 22, span);
            sources.retain(|source| !on_a_junction(source));
            assert!(sources.len() >= 8);
            let targets = random_points(&mut draw, 14, span);
            let picked = (0..edges.len() / 8)
                .map(|_| edges[draw.below(edges.len())])
                .collect::<Vec<_>>();
            let durations = searched.matrix(request(&sources, &targets, profile)).cells;
            let mut durations = durations
                .iter()
                .filter_map(|cell| cell.duration_s)
                .collect::<Vec<_>>();
            durations.sort_by(f64::total_cmp);
            let median = durations[durations.len() / 2] * (1.0 + 1e-9);
            for costs in [
                "plain",
                "speed cap",
                "avoided",
                "dearer",
                "blocked",
                "cut off",
            ] {
                let request = |include_edge_ids: bool| {
                    let mut request = request(&sources, &targets, profile);
                    request.include_edge_ids = include_edge_ids;
                    let options = &mut request.options;
                    match costs {
                        "speed cap" => options.costing.top_speed_kph = Some(20.0),
                        "avoided" => options.costing.avoid_tracks = 0.8,
                        "dearer" => options
                            .edge_cost_multipliers
                            .extend(picked.iter().map(|edge| (*edge, 3.0))),
                        "blocked" => options.blocked_edge_ids.extend(&picked),
                        "cut off" => request.max_duration_s = Some(median),
                        _ => {}
                    }
                    request
                };
                let expected = searched.matrix(request(true)).cells;
                // The second one finds the first one's metrics.
                for round in ["first", "second"] {
                    let context = format!("{name} {profile:?} {costs} {round}");
                    let mut cells = prepared.matrix(request(true)).cells;
                    assert_same_cells(&expected, &cells, &context);
                    for cell in &mut cells {
                        for pair in cell.edge_ids.windows(2) {
                            let (end, start) = (ends[&pair[0]].1, ends[&pair[1]].0);
                            assert_eq!(end, start, "{context}: {cell:?}");
                        }
                        cell.edge_ids.clear();
                    }
                    let without_edges = prepared.matrix(request(false)).cells;
                    assert_same_cells(&cells, &without_edges, &context);
                }
                assert_eq!(turn_bytes(&searched), 0, "{name} {profile:?} {costs}");
            }
            assert!(turn_bytes(&prepared) > 0, "{name} {profile:?}");
        }
        let stats = prepared.package().memory_stats();
        assert!(stats.budgeted_bytes >= stats.matrix_turn_bytes);
        prepared.package().set_memory_budget(Some(0));
        assert_eq!(turn_bytes(&prepared), 0);
    }
}
