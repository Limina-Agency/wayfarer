//! Hazard scenarios and criticality scans on Monaco, compiled once to a
//! temporary package: closures that cut a known pair's path, scenarios that
//! change nothing, the ranking of used and unused roads, partial scans, and
//! equality with the plain requests the comparisons stand for.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;

use wayfarer::{
    CancelToken, CriticalityCandidateSource, CriticalityCandidates, CriticalityGeometry,
    CriticalityRequest, CriticalityStop, GeoPoint, MobilityProfile, NearestRequest, ProjectRequest,
    RouteCancellation, RouteError, RouteIsochroneContour, RouteIsochroneMetric,
    RouteIsochronePolygonOptions, RouteIsochroneRequest, RouteMatrixCellStatus, RouteMatrixRequest,
    RouteMatrixResult, RouteOverlay, RouteOverlayGeometryKind, RouteOverlayPolicy, RoutingEngine,
    ScenarioBase, ScenarioKind, ScenarioNearestRequest, ScenarioRequest, ScenarioStatus,
};
use wayfarer_compiler::{CancelToken as CompileCancel, CompileRequest, compile};

/// Monaco, compiled once (the directory lives as long as the process).
fn engine() -> &'static RoutingEngine {
    static ENGINE: OnceLock<(tempfile::TempDir, RoutingEngine)> = OnceLock::new();
    &ENGINE
        .get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
            let output = dir.path().join("monaco.mrt");
            let request = CompileRequest::new(&pbf, &output)
                .country("MC")
                .graph_id("monaco");
            compile(&request, &CompileCancel::new(), |_| {}).unwrap();
            let engine = RoutingEngine::open(&output).unwrap();
            (dir, engine)
        })
        .1
}

/// Points across Monaco, from the CLI checks.
fn points() -> Vec<GeoPoint> {
    [
        (43.7397, 7.4275),
        (43.7350, 7.4210),
        (43.7290, 7.4160),
        (43.7380, 7.4240),
        (43.7310, 7.4200),
    ]
    .map(|(lat, lng)| GeoPoint::new(lat, lng))
    .to_vec()
}

const PROFILE: MobilityProfile = MobilityProfile::Wheeled;

fn baseline() -> RouteMatrixResult {
    engine().matrix(RouteMatrixRequest::new(points(), points(), PROFILE))
}

/// A middle edge of the path from point 0 to point 2.
fn used_edge(baseline: &RouteMatrixResult) -> u64 {
    let cell = &baseline.cells[2];
    assert_eq!((cell.source_index, cell.target_index), (0, 2));
    assert_eq!(cell.status, RouteMatrixCellStatus::Reachable, "{cell:?}");
    cell.edge_ids[cell.edge_ids.len() / 2]
}

/// A small square polygon around the middle of `edge_id`'s shape.
fn square_around(edge_id: u64, half_side_deg: f64) -> Vec<GeoPoint> {
    let record = engine().route_graph_view().edge_by_id(edge_id).unwrap();
    let shape = &record.geometry;
    let GeoPoint { lat, lng } = shape[shape.len() / 2];
    let (lat, lng) = if shape.len() == 2 {
        (
            (shape[0].lat + shape[1].lat) / 2.0,
            (shape[0].lng + shape[1].lng) / 2.0,
        )
    } else {
        (lat, lng)
    };
    vec![
        GeoPoint::new(lat - half_side_deg, lng - half_side_deg),
        GeoPoint::new(lat - half_side_deg, lng + half_side_deg),
        GeoPoint::new(lat + half_side_deg, lng + half_side_deg),
        GeoPoint::new(lat + half_side_deg, lng - half_side_deg),
    ]
}

fn closure(points: Vec<GeoPoint>) -> RouteOverlay {
    RouteOverlay::new(
        RouteOverlayGeometryKind::Polygon,
        points,
        RouteOverlayPolicy::NoGo,
        1,
    )
}

#[test]
fn a_closure_on_a_used_road_slows_or_cuts_its_pair_and_equals_the_plain_matrices() {
    let engine = engine();
    let base = baseline();
    let flood = closure(square_around(used_edge(&base), 0.0002));
    let request = ScenarioRequest::new(
        ScenarioBase::Matrix(RouteMatrixRequest::new(points(), points(), PROFILE)),
        vec![flood.clone()],
    );
    let result = engine.compare_scenario(request).unwrap();
    assert_eq!(result.kind, ScenarioKind::Matrix);
    assert_eq!(result.overlay_count, 1);
    assert!(result.overlay_edge_count > 0);
    let matrix = result.matrix.unwrap();
    assert_eq!(matrix.cells.len(), 25);
    let cut = &matrix.cells[2];
    assert!(
        matches!(cut.status, ScenarioStatus::Slower | ScenarioStatus::CutOff),
        "{cut:?}"
    );
    if cut.status == ScenarioStatus::Slower {
        assert!(cut.delta_s.unwrap() >= 1.0);
    }
    // The summary counts every cell once.
    let summary = &matrix.summary;
    assert_eq!(
        summary.unchanged_count
            + summary.slower_count
            + summary.faster_count
            + summary.cut_off_count
            + summary.reconnected_count
            + summary.unreachable_count,
        25
    );
    assert!(summary.slower_count + summary.cut_off_count >= 1);

    // Before is the base matrix, after the base matrix with the closure.
    let before = baseline();
    let mut with_flood = RouteMatrixRequest::new(points(), points(), PROFILE);
    with_flood.overlays.push(flood);
    let after = engine.matrix(with_flood);
    for (index, cell) in matrix.cells.iter().enumerate() {
        let (b, a) = (&before.cells[index], &after.cells[index]);
        assert_eq!(
            (
                cell.before.status,
                cell.before.duration_s,
                cell.before.distance_m
            ),
            (b.status, b.duration_s, b.distance_m)
        );
        assert_eq!(
            (
                cell.after.status,
                cell.after.duration_s,
                cell.after.distance_m
            ),
            (a.status, a.duration_s, a.distance_m)
        );
        assert_eq!(cell.before.edge_ids, b.edge_ids);
    }

    // `onlyChanged` keeps the changed cells and the same summary.
    let request = ScenarioRequest::new(
        ScenarioBase::Matrix(RouteMatrixRequest::new(points(), points(), PROFILE)),
        vec![closure(square_around(used_edge(&base), 0.0002))],
    )
    .with_only_changed(true);
    let changed = engine.compare_scenario(request).unwrap().matrix.unwrap();
    assert_eq!(&changed.summary, summary);
    assert!(changed.cells.iter().all(|cell| !matches!(
        cell.status,
        ScenarioStatus::Unchanged | ScenarioStatus::Unreachable
    )));
    assert_eq!(
        changed.cells.len(),
        summary.slower_count
            + summary.faster_count
            + summary.cut_off_count
            + summary.reconnected_count
    );
}

#[test]
fn a_scenario_without_effect_changes_nothing() {
    let engine = engine();
    // No overlays at all, and a polygon out at sea that covers no road.
    let sea = vec![
        GeoPoint::new(43.70, 7.50),
        GeoPoint::new(43.70, 7.51),
        GeoPoint::new(43.71, 7.51),
        GeoPoint::new(43.71, 7.50),
    ];
    for overlays in [Vec::new(), vec![closure(sea)]] {
        let result = engine
            .compare_scenario(ScenarioRequest::new(
                ScenarioBase::Matrix(RouteMatrixRequest::new(points(), points(), PROFILE)),
                overlays,
            ))
            .unwrap();
        assert_eq!(result.overlay_edge_count, 0);
        let matrix = result.matrix.unwrap();
        assert_eq!(matrix.summary.unchanged_count, 25, "{:?}", matrix.summary);
        assert_eq!(matrix.summary.total_delta_s, 0.0);
        assert!(
            matrix
                .cells
                .iter()
                .all(|cell| cell.status == ScenarioStatus::Unchanged && cell.delta_s == Some(0.0))
        );
    }
}

#[test]
fn nearest_scenarios_equal_nearest_requests_before_and_after() {
    let engine = engine();
    let base = baseline();
    let flood = closure(square_around(used_edge(&base), 0.0002));
    let places = points();
    let facilities = vec![
        GeoPoint::new(43.7290, 7.4160),
        GeoPoint::new(43.7397, 7.4275),
    ];
    let result = engine
        .compare_scenario(ScenarioRequest::new(
            ScenarioBase::Nearest(
                ScenarioNearestRequest::new(places.clone(), facilities.clone(), PROFILE).with_k(2),
            ),
            vec![flood.clone()],
        ))
        .unwrap();
    let nearest = result.nearest.unwrap();
    assert_eq!(nearest.places.len(), places.len());
    for place in &nearest.places {
        let mut request =
            NearestRequest::new(places[place.place_index], facilities.clone(), 2, PROFILE);
        let before = engine.nearest(request.clone()).unwrap();
        request.overlays.push(flood.clone());
        let after = engine.nearest(request).unwrap();
        let hits = |hits: &[wayfarer::NearestHit]| {
            hits.iter()
                .map(|hit| (hit.target_index, hit.duration_s, hit.distance_m))
                .collect::<Vec<_>>()
        };
        let facilities = |facilities: &[wayfarer::ScenarioFacility]| {
            facilities
                .iter()
                .map(|f| (f.facility_index, f.duration_s, f.distance_m))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            facilities(&place.before),
            hits(&before.hits),
            "place {}",
            place.place_index
        );
        assert_eq!(
            facilities(&place.after),
            hits(&after.hits),
            "place {}",
            place.place_index
        );
    }
    let summary = &nearest.summary;
    assert_eq!(summary.place_count, places.len());
}

#[test]
fn isochrone_scenarios_lose_the_closed_roads_and_equal_the_plain_isochrones() {
    let engine = engine();
    let base = baseline();
    let edge = used_edge(&base);
    let flood = closure(square_around(edge, 0.0002));
    let mut isochrone = RouteIsochroneRequest::new(
        points()[0],
        PROFILE,
        vec![
            RouteIsochroneContour {
                contour: 300.0,
                metric: RouteIsochroneMetric::TimeSeconds,
            },
            RouteIsochroneContour {
                contour: 900.0,
                metric: RouteIsochroneMetric::TimeSeconds,
            },
        ],
    );
    isochrone.polygons = Some(RouteIsochronePolygonOptions::default());
    let near_origin = GeoPoint::new(43.7397, 7.4275);
    let result = engine
        .compare_scenario(
            ScenarioRequest::new(
                ScenarioBase::Isochrone(isochrone.clone()),
                vec![flood.clone()],
            )
            .with_points_of_interest(vec![near_origin, GeoPoint::new(43.70, 7.50)]),
        )
        .unwrap();
    let diff = result.isochrone.unwrap();
    assert_eq!(diff.before, engine.isochrone(isochrone.clone()).unwrap());
    let mut flooded = isochrone.clone();
    flooded.overlays.push(flood);
    assert_eq!(diff.after, engine.isochrone(flooded).unwrap());
    // The 15-minute contour reached the closed road before, not after.
    let largest = &diff.contours[1];
    assert!(largest.lost_edge_count >= 1, "{largest:?}");
    assert!(largest.lost_edge_ids.contains(&edge), "{largest:?}");
    let (before, after, lost, gained) = (
        largest.area_before_m2.unwrap(),
        largest.area_after_m2.unwrap(),
        largest.area_lost_m2.unwrap(),
        largest.area_gained_m2.unwrap(),
    );
    assert!(before > 0.0 && after > 0.0 && lost >= 0.0 && gained >= 0.0);
    // The difference regions add up, to within the rings' interpolation.
    assert!(
        (before - lost + gained - after).abs() <= 0.05 * before,
        "{before} - {lost} + {gained} vs {after}"
    );
    assert!(largest.lost_polygon.is_some() && diff.polygons.is_some());
    // The origin's own street stays reached; a point at sea snaps nowhere.
    let points = &diff.points_of_interest;
    assert_eq!(points.len(), 2);
    assert_eq!(points[0].statuses, [ScenarioStatus::Unchanged; 2]);
    assert!(points[1].no_candidate);
    assert_eq!(points[1].statuses, [ScenarioStatus::Unreachable; 2]);
}

#[test]
fn scenario_requests_are_checked() {
    let engine = engine();
    let base = || ScenarioBase::Matrix(RouteMatrixRequest::new(points(), points(), PROFILE));
    let error = engine
        .compare_scenario(
            ScenarioRequest::new(base(), Vec::new()).with_points_of_interest(vec![points()[0]]),
        )
        .unwrap_err();
    assert!(
        matches!(error, RouteError::InvalidRequest { .. }),
        "{error}"
    );
    let error = engine
        .compare_scenario(ScenarioRequest::new(base(), Vec::new()).with_min_change_s(-1.0))
        .unwrap_err();
    assert!(
        matches!(error, RouteError::InvalidRequest { .. }),
        "{error}"
    );
    let token = CancelToken::new();
    token.clone().cancel();
    let error = engine
        .compare_scenario(
            ScenarioRequest::new(base(), Vec::new())
                .with_cancellation(RouteCancellation::default().with_token(token)),
        )
        .unwrap_err();
    assert_eq!(
        error,
        RouteError::Cancelled {
            deadline_exceeded: false
        }
    );
}

/// Edges near the middle of Monaco that no path between the points uses.
fn unused_edge(baseline: &RouteMatrixResult) -> u64 {
    let used = baseline
        .cells
        .iter()
        .flat_map(|cell| cell.edge_ids.iter().copied())
        .collect::<BTreeSet<_>>();
    let near = engine().project(&ProjectRequest {
        geometry_kind: RouteOverlayGeometryKind::Point,
        points: vec![GeoPoint::new(43.7330, 7.4190)],
        projection_distance_m: 300,
    });
    *near
        .edge_ids
        .iter()
        .find(|edge| {
            !used.contains(edge)
                && engine()
                    .route_graph_view()
                    .opposing_edge_id(**edge)
                    .is_none_or(|opposing| !used.contains(&opposing))
        })
        .expect("an unused edge near the centre")
}

#[test]
fn criticality_ranks_a_used_road_above_an_unused_one_and_skipping_changes_nothing() {
    let engine = engine();
    let base = baseline();
    let (used, unused) = (used_edge(&base), unused_edge(&base));
    let request = CriticalityRequest::matrix(
        points(),
        points(),
        PROFILE,
        CriticalityCandidates::new()
            .with_edges(vec![unused, used])
            .with_geometry(
                CriticalityGeometry::new(
                    RouteOverlayGeometryKind::Polygon,
                    square_around(used, 0.0002),
                    0,
                )
                .with_id("flooded square"),
            ),
    );
    let result = engine.scan_criticality(request.clone()).unwrap();
    assert!(result.complete && result.stopped.is_none());
    assert_eq!(
        (result.candidate_count, result.evaluated_candidate_count),
        (3, 3)
    );
    assert_eq!(result.pair_count, 25);
    let by_index = |index: usize| {
        result
            .candidates
            .iter()
            .find(|candidate| candidate.candidate_index == index)
            .unwrap()
    };
    let (unused_impact, used_impact) = (by_index(0), by_index(1));
    assert_eq!(unused_impact.affected_pair_count, 0);
    assert_eq!(unused_impact.total_extra_s, 0.0);
    assert!(used_impact.affected_pair_count >= 1);
    assert!(used_impact.cut_off_pair_count + used_impact.changed_pair_count >= 1);
    assert!(
        used_impact.rank < unused_impact.rank,
        "{:?}",
        result.candidates
    );
    assert_eq!(result.candidates.last().unwrap().candidate_index, 0);
    assert_eq!(by_index(2).source, CriticalityCandidateSource::Geometry);
    assert_eq!(by_index(2).id.as_deref(), Some("flooded square"));
    assert!(!used_impact.geometry.is_empty());
    // Both directions of the listed edge are closed.
    assert_eq!(used_impact.edge_ids.len(), 2);

    // Searching every pair again gives the same impacts, with more work.
    let full = engine
        .scan_criticality(request.with_skip_unaffected_pairs(false))
        .unwrap();
    assert!(full.recomputed_cell_count > result.recomputed_cell_count);
    assert_eq!(full.skipped_pair_count, 0);
    for (pruned, every) in result.candidates.iter().zip(&full.candidates) {
        assert_eq!(pruned.candidate_index, every.candidate_index);
        assert_eq!(pruned.affected_pair_count, every.affected_pair_count);
        assert_eq!(pruned.facility_changed_count, every.facility_changed_count);
        assert_eq!(pruned.cut_off_pair_count, every.cut_off_pair_count);
        assert_eq!(pruned.changed_pair_count, every.changed_pair_count);
        assert!((pruned.total_extra_s - every.total_extra_s).abs() < 1e-6);
        assert!((pruned.worst_extra_s - every.worst_extra_s).abs() < 1e-6);
    }

    // The used road's impact is what a matrix with it closed says.
    let mut closed = RouteMatrixRequest::new(points(), points(), PROFILE);
    closed
        .options
        .blocked_edge_ids
        .extend(used_impact.edge_ids.iter().copied());
    let after = engine.matrix(closed);
    let (mut cut, mut extra) = (0, 0.0);
    for (b, a) in base.cells.iter().zip(&after.cells) {
        match (b.status, a.status) {
            (RouteMatrixCellStatus::Reachable, RouteMatrixCellStatus::Reachable) => {
                extra += a.duration_s.unwrap() - b.duration_s.unwrap();
            }
            (RouteMatrixCellStatus::Reachable, _) => cut += 1,
            _ => {}
        }
    }
    assert_eq!(used_impact.cut_off_pair_count, cut);
    assert!(
        (used_impact.total_extra_s - extra).abs() < 1e-6,
        "{} vs {extra}",
        used_impact.total_extra_s
    );
}

#[test]
fn nearest_criticality_measures_each_place_to_its_nearest_facility() {
    let engine = engine();
    let base = baseline();
    let used = used_edge(&base);
    let result = engine
        .scan_criticality(CriticalityRequest::nearest(
            points(),
            vec![points()[2]],
            PROFILE,
            CriticalityCandidates::new().with_edges(vec![used]),
        ))
        .unwrap();
    assert_eq!(result.pair_count, 5);
    let impact = &result.candidates[0];
    // Point 0's trip to point 2 crosses the edge.
    assert!(impact.affected_pair_count >= 1, "{impact:?}");
}

#[test]
fn a_time_budget_returns_the_candidates_evaluated_so_far() {
    let engine = engine();
    // Many candidates, each searching every pair again.
    let edges = engine
        .project(&ProjectRequest {
            geometry_kind: RouteOverlayGeometryKind::Point,
            points: vec![GeoPoint::new(43.7350, 7.4210)],
            projection_distance_m: 2_000,
        })
        .edge_ids
        .into_iter()
        .take(1_000)
        .collect::<Vec<_>>();
    assert!(edges.len() >= 200, "{}", edges.len());
    let request = CriticalityRequest::matrix(
        points(),
        points(),
        PROFILE,
        CriticalityCandidates::new().with_edges(edges.clone()),
    )
    .with_skip_unaffected_pairs(false)
    .with_include_geometry(false);
    let mut budget = 1;
    loop {
        match engine.scan_criticality(request.clone().with_time_budget_ms(budget)) {
            Err(RouteError::Cancelled { .. }) => {}
            Err(error) => panic!("{error}"),
            Ok(result) if result.complete => panic!("finished within {budget} ms"),
            Ok(result) => {
                assert_eq!(result.stopped, Some(CriticalityStop::TimeBudget));
                assert_eq!(result.candidate_count, edges.len());
                assert!(result.evaluated_candidate_count < edges.len());
                assert_eq!(
                    result.evaluated_candidate_count + result.unevaluated_candidate_indexes.len(),
                    edges.len()
                );
                assert_eq!(result.candidates.len(), result.evaluated_candidate_count);
                return;
            }
        }
        budget *= 2;
        assert!(budget < 60_000, "the baseline never finished");
    }
}

#[test]
fn criticality_requests_are_checked() {
    let engine = engine();
    let candidates = CriticalityCandidates::new().with_edges(vec![1]);
    let mixed = CriticalityRequest::matrix(points(), points(), PROFILE, candidates.clone())
        .with_places(points())
        .with_facilities(points());
    assert!(matches!(
        engine.scan_criticality(mixed).unwrap_err(),
        RouteError::InvalidRequest { .. }
    ));
    let too_many = CriticalityRequest::matrix(points(), points(), PROFILE, candidates)
        .with_max_candidates(wayfarer::limits::MAX_CRITICALITY_CANDIDATES + 1);
    assert!(matches!(
        engine.scan_criticality(too_many).unwrap_err(),
        RouteError::RequestTooLarge { .. }
    ));
}
