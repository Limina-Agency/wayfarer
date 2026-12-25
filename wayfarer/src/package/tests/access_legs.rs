//! Costed off-network access legs (FEAT-X1, `crate::access`).

use super::sar_stage0::large_grid_graph;
use super::search_core_fixes::small_graph;
use super::*;

/// The centres of some of the large grid's blocks, 100 m from their four
/// roads.
pub(super) fn block_points() -> Vec<GeoPoint> {
    vec![
        GeoPoint::new(0.0009, 0.0009),
        GeoPoint::new(0.0045, 0.0063),
        GeoPoint::new(0.0081, 0.0027),
        GeoPoint::new(0.0117, 0.0117),
        GeoPoint::new(0.0027, 0.0099),
    ]
}

fn with_access(request: &mut LegRequest) {
    request.options.off_network = Some(crate::access::RouteOffNetworkOptions::default());
}

/// A route with access legs: the same totals as the oracle's, each
/// stretch from the requested point in the leg's distance, duration, cost,
/// geometry, shape segments and maneuvers.
#[test]
fn access_leg_routes_match_the_reference_and_include_their_stretches() {
    use crate::types::{RouteManeuverKind, RouteShapeDynamicOverlayKind, RouteShapeQualityFlag};
    let dir = tempdir().unwrap();
    let reader = persist(&large_grid_graph(), &dir.path().join("access.mrt"));
    let (oracle, compact) = engines(&reader);
    let mut compared = 0;
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in block_points() {
            for destination in block_points() {
                if origin == destination {
                    continue;
                }
                let expected = route(&oracle, origin, destination, profile, with_access).unwrap();
                let actual = route(&compact, origin, destination, profile, with_access).unwrap();
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                for (left, right) in [
                    (expected.cost, actual.cost),
                    (expected.duration_s, actual.duration_s),
                    (expected.distance_m, actual.distance_m),
                ] {
                    assert!(
                        (left - right).abs() <= 1e-4 * left.max(1.0),
                        "{context}: {left} vs {right}"
                    );
                }
                compared += 1;
                let summary = actual.off_network.clone().expect("access summary");
                let (start, end) = (summary.origin.unwrap(), summary.destination.unwrap());
                assert_eq!(start.point, origin, "{context}");
                assert_eq!(end.point, destination, "{context}");
                assert!(
                    start.distance_m > 90.0 && end.distance_m > 90.0,
                    "{context}"
                );
                // Walkers pay twice their time, vehicles one and a half times.
                let factor = if profile == MobilityProfile::OnFoot {
                    2.0
                } else {
                    1.5
                };
                assert!((start.cost - factor * start.duration_s).abs() < 1e-9);
                // The totals are the road's plus both stretches.
                let road_m = actual.legs[0]
                    .edges
                    .iter()
                    .map(|edge| edge.distance_m)
                    .sum::<f64>();
                assert!(
                    (actual.distance_m - road_m - start.distance_m - end.distance_m).abs()
                        <= 1e-6 * actual.distance_m,
                    "{context}"
                );
                assert!(
                    (actual.legs[0].distance_m - actual.distance_m).abs() <= 1e-9,
                    "{context}"
                );
                // The geometry starts and ends at the requested points.
                assert_eq!(actual.geometry.first(), Some(&origin), "{context}");
                assert_eq!(actual.geometry.last(), Some(&destination), "{context}");
                assert_eq!(actual.legs[0].geometry, actual.geometry);
                let segments = &actual.legs[0].shape_segments;
                for segment in [&segments[0], segments.last().unwrap()] {
                    assert!(
                        segment
                            .quality_flags
                            .contains(&RouteShapeQualityFlag::OffNetworkAccess)
                    );
                    assert_eq!(
                        segment.dynamic_overlay.as_ref().unwrap().kind,
                        RouteShapeDynamicOverlayKind::AccessLeg
                    );
                }
                assert_eq!(segments[0].begin_shape_index, 0);
                assert_eq!(
                    segments.last().unwrap().end_shape_index,
                    actual.geometry.len() - 1
                );
                // A stretch's maneuver starts the leg and another ends it.
                let maneuvers = &actual.maneuvers;
                assert_eq!(maneuvers[0].kind, RouteManeuverKind::Start);
                assert_eq!(maneuvers[0].instruction_key, "route.access_depart");
                assert_eq!(
                    maneuvers
                        .iter()
                        .filter(|maneuver| maneuver.kind == RouteManeuverKind::Start)
                        .count(),
                    1,
                    "{context}"
                );
                let arrive = &maneuvers[maneuvers.len() - 2];
                assert_eq!(arrive.instruction_key, "route.access_arrive");
                let destination_maneuver = maneuvers.last().unwrap();
                assert_eq!(destination_maneuver.kind, RouteManeuverKind::Destination);
                assert_eq!(
                    destination_maneuver.begin_shape_index,
                    actual.geometry.len() - 1
                );
                assert!(
                    maneuvers
                        .windows(2)
                        .all(|pair| pair[0].begin_shape_index <= pair[1].begin_shape_index),
                    "{context}"
                );
                // Navigation durations add up to the leg's.
                let navigation = crate::RouteNavigationInput::from_leg(&actual);
                let durations = navigation
                    .shape_segment_durations_seconds
                    .iter()
                    .sum::<f64>();
                assert!(
                    (durations + junction_delays(&actual) - actual.duration_s).abs()
                        <= 1e-6 * actual.duration_s,
                    "{context}: {durations} vs {}",
                    actual.duration_s
                );
            }
        }
    }
    assert!(compared >= 40, "{compared}");
}

fn junction_delays(leg: &LegResult) -> f64 {
    leg.legs
        .iter()
        .flat_map(|leg| &leg.edges)
        .map(|edge| edge.junction_delay_s)
        .sum()
}

/// A pricer for the tests: every candidate's access at its own made-up
/// price, unlike the straight-line formula, with a bent path through a point
/// beside the line; candidates on edges whose id is a multiple of 3 are
/// dropped. It records the roles it was asked for.
struct TestPricer {
    roles: std::sync::Mutex<Vec<crate::access::AccessRole>>,
}

impl crate::access::AccessPricer for TestPricer {
    fn price(&self, query: crate::access::AccessQuery<'_>) -> Vec<crate::CorrelatedLocation> {
        self.roles.lock().unwrap().push(query.role);
        query
            .candidates
            .into_iter()
            .filter(|candidate| candidate.edge_id % 3 != 0)
            .map(|mut candidate| {
                let d = candidate.distance_m;
                let bend = GeoPoint::new(
                    (query.point.lat + candidate.snapped_point.lat) / 2.0 + 0.0002,
                    (query.point.lng + candidate.snapped_point.lng) / 2.0,
                );
                let path = match query.role {
                    crate::access::AccessRole::Origin => {
                        vec![query.point, bend, candidate.snapped_point]
                    }
                    crate::access::AccessRole::Destination => {
                        vec![candidate.snapped_point, bend, query.point]
                    }
                };
                let access = candidate.access.as_mut().unwrap();
                access.priced = Some(std::sync::Arc::new(crate::access::PricedAccess {
                    cost: 3.0 * d + 7.0 + (candidate.edge_id % 5) as f64 * 10.0,
                    duration_s: d / 0.9 + 5.0,
                    distance_m: 1.3 * d,
                    path,
                    pricing: None,
                }));
                candidate
            })
            .collect()
    }
}

fn with_pricer(pricer: &std::sync::Arc<TestPricer>) -> impl Fn(&mut LegRequest) + '_ {
    move |request: &mut LegRequest| {
        request.options.off_network = Some(crate::access::RouteOffNetworkOptions {
            pricer: Some(crate::access::AccessPricerHandle(pricer.clone())),
            ..Default::default()
        });
    }
}

/// A priced access (portals' seam, `docs/design/portals.md`): engine and
/// oracle route and build matrices on the pricer's candidates and prices, the
/// totals are the road's plus the priced stretches, the drawn stretch is the
/// priced path, and the pricer learns which end each point is.
#[test]
fn priced_access_routes_and_matrices_match_the_reference() {
    let dir = tempdir().unwrap();
    let reader = persist(&large_grid_graph(), &dir.path().join("priced.mrt"));
    let (oracle, compact) = engines(&reader);
    let pricer = std::sync::Arc::new(TestPricer {
        roles: Default::default(),
    });
    let mut compared = 0;
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in block_points() {
            for destination in block_points() {
                if origin == destination {
                    continue;
                }
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                pricer.roles.lock().unwrap().clear();
                let actual =
                    route(&compact, origin, destination, profile, with_pricer(&pricer)).unwrap();
                assert_eq!(
                    *pricer.roles.lock().unwrap(),
                    [
                        crate::access::AccessRole::Origin,
                        crate::access::AccessRole::Destination
                    ],
                    "{context}"
                );
                let expected =
                    route(&oracle, origin, destination, profile, with_pricer(&pricer)).unwrap();
                for (left, right) in [
                    (expected.cost, actual.cost),
                    (expected.duration_s, actual.duration_s),
                    (expected.distance_m, actual.distance_m),
                ] {
                    assert!(
                        (left - right).abs() <= 1e-4 * left.max(1.0),
                        "{context}: {left} vs {right}"
                    );
                }
                compared += 1;
                assert_ne!(actual.origin.edge_id % 3, 0, "{context}");
                assert_ne!(actual.destination.edge_id % 3, 0, "{context}");
                let summary = actual.off_network.clone().expect("access summary");
                let (start, end) = (summary.origin.unwrap(), summary.destination.unwrap());
                let snap = actual.origin.distance_m;
                assert!((start.distance_m - 1.3 * snap).abs() < 1e-9, "{context}");
                assert!((start.duration_s - (snap / 0.9 + 5.0)).abs() < 1e-9);
                let road_m = actual.legs[0]
                    .edges
                    .iter()
                    .map(|edge| edge.distance_m)
                    .sum::<f64>();
                assert!(
                    (actual.distance_m - road_m - start.distance_m - end.distance_m).abs()
                        <= 1e-6 * actual.distance_m,
                    "{context}"
                );
                // The drawn stretches are the priced paths: three points each.
                assert_eq!(actual.geometry.first(), Some(&origin), "{context}");
                assert_eq!(actual.geometry.last(), Some(&destination), "{context}");
                let segments = &actual.legs[0].shape_segments;
                assert_eq!(
                    (segments[0].begin_shape_index, segments[0].end_shape_index),
                    (0, 2),
                    "{context}"
                );
                let last = segments.last().unwrap();
                assert_eq!(
                    last.end_shape_index - last.begin_shape_index,
                    2,
                    "{context}"
                );
            }
        }
        let mut matrix = crate::RouteMatrixRequest::new(block_points(), block_points(), profile);
        matrix.options.off_network = Some(crate::access::RouteOffNetworkOptions {
            pricer: Some(crate::access::AccessPricerHandle(pricer.clone())),
            ..Default::default()
        });
        let expected = oracle.matrix(matrix.clone());
        let actual = compact.matrix(matrix);
        assert_matrix_parity(&expected, &actual);
        for cell in &actual.cells {
            if cell.source_index == cell.target_index {
                continue;
            }
            let routed = route(
                &compact,
                block_points()[cell.source_index],
                block_points()[cell.target_index],
                profile,
                with_pricer(&pricer),
            )
            .unwrap();
            assert!(
                (cell.cost.unwrap() - routed.cost).abs() <= 1e-6 * routed.cost,
                "{profile:?} cell {}->{}",
                cell.source_index,
                cell.target_index
            );
        }
    }
    assert!(compared >= 40, "{compared}");
}

/// A flat synthetic terrain and its surface over `large_grid_graph`, 1"
/// posts on 3 × 3 blocks around 0° N, 0° E, grassland everywhere: with a
/// fence on every post of the column the north-south road at 0.0054° E runs
/// through when `fenced`.
#[cfg(feature = "terrain")]
fn grid_terrain_pricer(fenced: bool) -> crate::portals::TerrainPricer {
    use wayfarer_terrain::incident::{Incident, Settings};
    use wayfarer_terrain::lattice::{BLOCK, BLOCK_POSTS, BlockId, Spacing};
    use wayfarer_terrain::profile::Rules;
    use wayfarer_terrain::terrain::Terrain;
    let spacing = Spacing::new(120).unwrap();
    let fence_column = (0.0054_f64 * 432_000.0 / 120.0).round() as i64;
    let mut blocks = Vec::new();
    for bi in -1..=1 {
        for bj in -1..=1 {
            blocks.push(BlockId { bi, bj });
        }
    }
    let n = blocks.len() * BLOCK_POSTS;
    let (mut dm, steep, cover, conf, mut lines) = (
        vec![0; n],
        vec![0; n],
        vec![3; n],
        vec![1; n],
        vec![0u16; n],
    );
    for (k, block) in blocks.iter().enumerate() {
        for q in 0..BLOCK_POSTS {
            let (i, j) = (
                block.i0() + (q / BLOCK) as i64,
                block.j0() + (q % BLOCK) as i64,
            );
            // A gentle rise to the north-east: slopes cost by direction.
            dm[k * BLOCK_POSTS + q] = (2_000 + 3 * i + 2 * j) as i32;
            if fenced && j == fence_column {
                lines[k * BLOCK_POSTS + q] = wayfarer_terrain::lines::FENCE;
            }
        }
    }
    let terrain = Terrain::new(spacing, blocks, dm, steep, cover, conf, lines).unwrap();
    let mut incident = Incident::new(
        wayfarer_terrain::surface::NO_INCIDENT,
        &terrain,
        None,
        vec![Rules::walker_default(), Rules::vehicle()],
        Settings::default(),
    )
    .unwrap();
    incident.surface_at(1_795_510_800).unwrap();
    crate::portals::TerrainPricer::from_incident(&incident).unwrap()
}

#[cfg(feature = "terrain")]
fn with_terrain(
    pricer: &std::sync::Arc<crate::portals::TerrainPricer>,
    max_candidates: Option<usize>,
) -> impl Fn(&mut LegRequest) + '_ {
    move |request: &mut LegRequest| {
        request.options.off_network = Some(crate::access::RouteOffNetworkOptions {
            pricer: Some(crate::access::AccessPricerHandle(pricer.clone())),
            max_candidates,
            ..Default::default()
        });
    }
}

/// Portals (`docs/design/portals.md`): endpoints on open ground are priced by
/// the terrain. Engine and oracle agree on routes and matrices, totals are the
/// road's plus the terrain stretches with their switch costs, the drawn
/// stretch runs from the requested point over lattice posts to the join, a
/// point on a road keeps X1's straight line, and no portal lies on a fenced
/// post.
#[cfg(feature = "terrain")]
#[test]
fn terrain_portals_match_the_reference() {
    let dir = tempdir().unwrap();
    let reader = persist(&large_grid_graph(), &dir.path().join("portals.mrt"));
    let (oracle, compact) = engines(&reader);
    let on_fenced_road = |point: GeoPoint| (point.lng - 0.0054).abs() < 1e-9;
    let mut fenced_road_used = 0;
    let mut truncations = 0;
    let mut compared = 0;
    for fenced in [false, true] {
        let pricer = std::sync::Arc::new(grid_terrain_pricer(fenced));
        let surface_hash = wayfarer_terrain::hex(&pricer.surface().content_hash());
        for profile in [MobilityProfile::OnFoot, MobilityProfile::Wheeled] {
            let switch_s = if profile == MobilityProfile::OnFoot {
                pricer.walker.switch_cost_s
            } else {
                pricer.vehicle.switch_cost_s
            };
            // block points, and one 44 m east of the fenced road
            let mut points = block_points();
            points.push(GeoPoint::new(0.0045, 0.0058));
            for &origin in &points {
                for &destination in &points {
                    if origin == destination {
                        continue;
                    }
                    let context =
                        format!("fenced {fenced} {profile:?} {origin:?} -> {destination:?}");
                    // The straight-line default, so that endpoints cut.
                    let cut = with_terrain(&pricer, Some(crate::access::ACCESS_DEFAULT_CANDIDATES));
                    let actual = route(&compact, origin, destination, profile, &cut)
                        .unwrap_or_else(|| panic!("{context}: no route"));
                    let expected = route(&oracle, origin, destination, profile, &cut)
                        .unwrap_or_else(|| panic!("{context}: no oracle route"));
                    for (left, right) in [
                        (expected.cost, actual.cost),
                        (expected.duration_s, actual.duration_s),
                        (expected.distance_m, actual.distance_m),
                    ] {
                        assert!(
                            (left - right).abs() <= 1e-4 * left.max(1.0),
                            "{context}: {left} vs {right}"
                        );
                    }
                    compared += 1;
                    for end in [&actual.origin, &actual.destination] {
                        let priced = end
                            .access
                            .as_ref()
                            .and_then(|access| access.priced.as_ref())
                            .unwrap_or_else(|| panic!("{context}: not priced"));
                        assert!(priced.duration_s > switch_s, "{context}");
                        assert_eq!(priced.cost, priced.duration_s, "{context}");
                        assert!(priced.path.len() >= 2, "{context}");
                        let straight = wayfarer_package::haversine_m(
                            end.access.as_ref().unwrap().point,
                            end.snapped_point,
                        );
                        assert!(priced.distance_m >= straight - 1e-6, "{context}");
                        assert!(priced.distance_m <= straight * 1.2 + 40.0, "{context}");
                        // Grass on a gentle slope: about 0.8 m/s on foot, 3.3 m/s by car.
                        let pace = priced.distance_m / (priced.duration_s - switch_s);
                        let flat = if profile == MobilityProfile::OnFoot {
                            0.83
                        } else {
                            3.33
                        };
                        assert!(
                            pace > 0.7 * flat && pace < 1.3 * flat,
                            "{context}: {pace} m/s"
                        );
                        if on_fenced_road(end.snapped_point) {
                            assert!(!fenced, "{context}: a portal on a fenced post");
                            fenced_road_used += 1;
                        }
                    }
                    let summary = actual.off_network.clone().expect("access summary");
                    let (start, end) = (summary.origin.unwrap(), summary.destination.unwrap());
                    let road_m = actual.legs[0]
                        .edges
                        .iter()
                        .map(|edge| edge.distance_m)
                        .sum::<f64>();
                    assert!(
                        (actual.distance_m - road_m - start.distance_m - end.distance_m).abs()
                            <= 1e-6 * actual.distance_m,
                        "{context}"
                    );
                    // Each stretch says it is the terrain's, on which surface,
                    // how far to trust it and what the endpoint cut.
                    for stretch in [&start, &end] {
                        let pricing = stretch.pricing.as_ref().expect("terrain pricing");
                        assert_eq!(pricing.source, "terrain", "{context}");
                        assert_eq!(pricing.surface_hash.as_ref(), Some(&surface_hash));
                        let confidence = pricing.confidence.as_ref().unwrap();
                        assert!(!confidence.at_edge, "{context}");
                        assert_eq!(confidence.max_risk, 0, "{context}");
                        if let Some(truncated) = &pricing.truncated {
                            assert!(truncated.cut > 0, "{context}");
                            assert!(
                                truncated.best_cut_key_s >= truncated.worst_kept_key_s,
                                "{context}"
                            );
                            truncations += 1;
                        }
                    }
                    // More candidates can only make the route cheaper, and with a
                    // pricer the default keeps them all.
                    let all = route(
                        &compact,
                        origin,
                        destination,
                        profile,
                        with_terrain(&pricer, None),
                    )
                    .unwrap();
                    assert!(all.cost <= actual.cost + 1e-6, "{context}");
                    assert!(
                        all.off_network
                            .unwrap()
                            .origin
                            .unwrap()
                            .pricing
                            .unwrap()
                            .truncated
                            .is_none(),
                        "{context}"
                    );
                    assert_eq!(actual.geometry.first(), Some(&origin), "{context}");
                    assert_eq!(actual.geometry.last(), Some(&destination), "{context}");
                }
            }
            let mut matrix =
                crate::RouteMatrixRequest::new(block_points(), block_points(), profile);
            matrix.options.off_network = Some(crate::access::RouteOffNetworkOptions {
                pricer: Some(crate::access::AccessPricerHandle(pricer.clone())),
                ..Default::default()
            });
            assert_matrix_parity(&oracle.matrix(matrix.clone()), &compact.matrix(matrix));
        }
        // A point on a road snaps as X1 does: no terrain price.
        let on_road = GeoPoint::new(0.0018, 0.0009);
        let routed = route(
            &compact,
            on_road,
            block_points()[3],
            MobilityProfile::OnFoot,
            with_terrain(&pricer, None),
        )
        .unwrap();
        assert!(
            routed
                .origin
                .access
                .as_ref()
                .is_some_and(|access| access.priced.is_none())
        );
        assert!(
            routed
                .destination
                .access
                .as_ref()
                .is_some_and(|access| access.priced.is_some())
        );
    }
    assert!(compared >= 120, "{compared}");
    // Without the fence some routes leave or join the road at 0.0054° E.
    assert!(fenced_road_used > 0);
    // The walker's 500 m radius holds more than 16 directed edges.
    assert!(truncations > 0);
}

/// Every candidate within the radius pays its whole stretch, so the join may
/// move off the nearest road to a nearer point of a better one, and a
/// route's cost is never below its stretches'.
#[test]
fn access_legs_cost_more_than_the_free_snap() {
    let dir = tempdir().unwrap();
    let reader = persist(&large_grid_graph(), &dir.path().join("access-free.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    for origin in block_points() {
        for destination in block_points() {
            if origin == destination {
                continue;
            }
            let snapped = |configure: fn(&mut LegRequest)| {
                route(
                    &compact,
                    origin,
                    destination,
                    MobilityProfile::OnFoot,
                    |request| {
                        request.options.max_correlation_distance_m = 150;
                        configure(request);
                    },
                )
                .unwrap()
            };
            let free = snapped(|_| {});
            let costed = snapped(with_access);
            let summary = costed.off_network.clone().unwrap();
            let access = summary.origin.unwrap().cost + summary.destination.unwrap().cost;
            assert!(costed.cost >= access);
            // The free snap's road cost, plus its stretches priced, bounds the
            // costed route: it is one of the candidate pairs.
            let pricing = wayfarer_costing::profile_access(MobilityProfile::OnFoot);
            let priced_free = free.cost
                + pricing.cost_factor * (free.origin.distance_m + free.destination.distance_m)
                    / pricing.pace_mps;
            assert!(
                costed.cost <= priced_free + 1e-6 * priced_free,
                "{origin:?} -> {destination:?}: {} vs {priced_free}",
                costed.cost
            );
            assert!(costed.duration_s > free.duration_s);
        }
    }
}

/// Matrices with access legs match the oracle, pairwise and by rows, and a
/// cell is the route between its points.
#[test]
fn access_leg_matrices_match_the_reference_and_routes() {
    let dir = tempdir().unwrap();
    let reader = persist(&large_grid_graph(), &dir.path().join("access-matrix.mrt"));
    let (oracle, compact) = engines(&reader);
    let request = |sources: Vec<GeoPoint>, targets: Vec<GeoPoint>, profile| {
        let mut request = crate::RouteMatrixRequest::new(sources, targets, profile);
        request.options.off_network = Some(crate::access::RouteOffNetworkOptions::default());
        request
    };
    // More targets than the pairwise cut-off, so rows share one expansion.
    let many = (0..70)
        .map(|index| {
            let (row, col) = (index / 10, index % 10);
            GeoPoint::new(0.0004 + 0.0012 * row as f64, 0.0005 + 0.0013 * col as f64)
        })
        .collect::<Vec<_>>();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let pairwise = request(block_points(), block_points(), profile);
        let expected = oracle.matrix(pairwise.clone());
        let actual = compact.matrix(pairwise);
        assert_matrix_parity(&expected, &actual);
        for cell in &actual.cells {
            if cell.source_index == cell.target_index {
                continue;
            }
            let routed = route(
                &compact,
                block_points()[cell.source_index],
                block_points()[cell.target_index],
                profile,
                with_access,
            )
            .unwrap();
            for (cell_value, route_value) in [
                (cell.cost.unwrap(), routed.cost),
                (cell.duration_s.unwrap(), routed.duration_s),
                (cell.distance_m.unwrap(), routed.distance_m),
            ] {
                assert!(
                    (cell_value - route_value).abs() <= 1e-6 * route_value.max(1.0),
                    "{profile:?} cell {}->{}: matrix {cell_value} vs route {route_value}",
                    cell.source_index,
                    cell.target_index,
                );
            }
        }
        let rows = request(block_points()[..2].to_vec(), many.clone(), profile);
        let expected = oracle.matrix(rows.clone());
        let actual = compact.matrix(rows);
        assert_matrix_parity(&expected, &actual);
        for (left, right) in expected.cells.iter().zip(&actual.cells) {
            if let (Some(left), Some(right)) = (left.duration_s, right.duration_s) {
                assert!((left - right).abs() <= 1e-4 * left.max(1.0));
            }
            if let (Some(left), Some(right)) = (left.distance_m, right.distance_m) {
                assert!((left - right).abs() <= 1e-4 * left.max(1.0));
            }
        }
        assert!(
            actual
                .cells
                .iter()
                .filter(|cell| cell.cost.is_some())
                .count()
                > 100
        );
    }
}

/// Isochrones with access legs match the oracle on cost, time and distance
/// contours, start each candidate after its stretch, and reach the same
/// through an overlay patch as without it.
#[test]
fn access_leg_isochrones_match_the_reference() {
    let dir = tempdir().unwrap();
    let graph = large_grid_graph();
    let reader = persist(&graph, &dir.path().join("access-isochrone.mrt"));
    let (oracle, compact) = engines(&reader);
    // Part of a far edge no contour reaches is blocked: the isochrone then
    // searches through the overlay patch without changing what it reaches.
    let far = graph
        .graph
        .edge_references()
        .find(|edge| {
            graph.graph.node(edge.source()).source_node_id == Some(5_070)
                && graph.graph.node(edge.target()).source_node_id == Some(5_071)
        })
        .map(|edge| edge.weight().edge_id)
        .expect("directed edge");
    let overlay = crate::RouteDynamicOverlay::from_blocked_ranges(&[crate::RouteEdgeRange {
        edge_id: far,
        start_fraction: 0.4,
        end_fraction: 0.6,
    }]);
    assert!(!overlay.split_edge_ranges.is_empty());
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let limits = if profile == MobilityProfile::OnFoot {
            [200.0, 400.0, 600.0]
        } else {
            [60.0, 90.0, 120.0]
        };
        for order in [
            crate::RouteIsochroneOrder::Cost,
            crate::RouteIsochroneOrder::Time,
        ] {
            let mut request = grid_isochrone_request(profile, limits);
            request.origin = GeoPoint::new(0.0045, 0.0063);
            request.order = order;
            request.options.off_network = Some(crate::access::RouteOffNetworkOptions::default());
            let expected = oracle.isochrone(request.clone()).unwrap();
            let actual = compact.isochrone(request.clone()).unwrap();
            let context = format!("{profile:?} {order:?}");
            assert_isochrone_parity(&expected, &actual, &context);
            assert!(!actual.buckets[0].edge_ids.is_empty(), "{context}");
            let mut patched = request.clone();
            patched.options.dynamic_overlay = Some(overlay.clone());
            let through_patch = compact.isochrone(patched).unwrap();
            assert_isochrone_parity(&actual, &through_patch, &format!("{context} patch"));
            // A time contour shorter than the nearest stretch reaches nothing.
            let mut short = request.clone();
            short.contours = vec![crate::RouteIsochroneContour {
                contour: 10.0,
                metric: crate::RouteIsochroneMetric::TimeSeconds,
            }];
            let reached = compact.isochrone(short.clone()).unwrap();
            assert!(reached.buckets[0].edge_ids.is_empty(), "{context}");
            assert_isochrone_parity(&oracle.isochrone(short).unwrap(), &reached, &context);
        }
    }
}

/// A trip through an off-network waypoint passes through it: the leg
/// arriving there ends with a stretch to it, and the leg leaving starts
/// with one from it, with no gap between them.
#[test]
fn access_legs_pass_through_off_network_waypoints() {
    let dir = tempdir().unwrap();
    let reader = persist(&large_grid_graph(), &dir.path().join("access-trip.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    let points = block_points();
    let mut request =
        crate::RouteRequest::through([points[0], points[1], points[3]], MobilityProfile::OnFoot);
    request.options.off_network = Some(crate::access::RouteOffNetworkOptions::default());
    let trip = compact.route(request).unwrap();
    assert_eq!(trip.diagnostics.waypoint_gap_count, 0);
    assert!(trip.geometry.contains(&points[1]));
    assert_eq!(trip.geometry.first(), Some(&points[0]));
    assert_eq!(trip.geometry.last(), Some(&points[3]));
    let legs = trip
        .segments
        .iter()
        .map(|segment| segment.as_routed().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        legs[0]
            .off_network
            .as_ref()
            .unwrap()
            .destination
            .as_ref()
            .unwrap()
            .point,
        points[1]
    );
    assert_eq!(
        legs[1]
            .off_network
            .as_ref()
            .unwrap()
            .origin
            .as_ref()
            .unwrap()
            .point,
        points[1]
    );
    let total = legs.iter().map(|leg| leg.duration_s).sum::<f64>();
    assert!((trip.duration_s - total).abs() < 1e-9);
    // One Start for the trip; the waypoint maneuver runs on to the second
    // leg's road.
    assert_eq!(
        trip.maneuvers
            .iter()
            .filter(|maneuver| maneuver.kind == crate::types::RouteManeuverKind::Start)
            .count(),
        1
    );
    assert_eq!(
        trip.maneuvers
            .iter()
            .filter(|maneuver| maneuver.kind == crate::types::RouteManeuverKind::Waypoint)
            .count(),
        1
    );
    for maneuver in &trip.maneuvers {
        assert!(maneuver.end_shape_index < trip.geometry.len());
    }
}

/// X6: a costed SAR `off_network` puts the leg in the route's totals and
/// geometry, reports what it added, and matches the oracle, matrices and
/// routes alike.
#[test]
fn costed_sar_off_network_legs_are_in_the_totals() {
    let dir = tempdir().unwrap();
    let reader = persist(
        &large_grid_graph(),
        &dir.path().join("off-network-costed.mrt"),
    );
    let (oracle, compact) = engines(&reader);
    let far = GeoPoint::new(-0.0125, 0.0);
    let destination = GeoPoint::new(0.0063, 0.0072);
    let sar = |costed: bool| {
        let mut sar = crate::RouteSarOptions::default();
        sar.relaxations.off_network = Some(crate::sar::SarOffNetwork {
            max_leg_m: 2_000.0,
            costed,
        });
        sar
    };
    let request = |costed: bool| {
        let mut request = LegRequest::new(far, destination, MobilityProfile::Wheeled);
        request.options.sar = Some(sar(costed));
        request
    };
    let reported = compact.route_leg(request(false)).unwrap();
    let costed = compact.route_leg(request(true)).unwrap();
    let reference = oracle.route_leg(request(true)).unwrap();
    assert!((costed.cost - reference.cost).abs() <= 1e-4 * costed.cost);
    assert!((costed.duration_s - reference.duration_s).abs() <= 1e-4 * costed.duration_s);
    let stretch = costed
        .off_network
        .as_ref()
        .and_then(|summary| summary.origin.clone())
        .unwrap();
    // 1,390 m to the nearest road; chosen by total time, the join may lie
    // farther along it.
    assert!(
        (1_300.0..1_700.0).contains(&stretch.distance_m),
        "{stretch:?}"
    );
    let report = costed.sar.as_ref().unwrap();
    let leg = &report.uses[0];
    assert_eq!(leg.kind, crate::SarRelaxationKind::OffNetwork);
    assert!((leg.added_cost_s - stretch.cost).abs() < 1e-9);
    // At a cost factor of 1 the added cost is the added duration.
    assert_eq!(
        stretch.cost_factor,
        crate::access::SAR_OFF_NETWORK_COST_FACTOR
    );
    assert!((leg.added_cost_s - stretch.duration_s).abs() < 1e-9);
    assert_eq!(leg.geometry.first(), Some(&far));
    assert!(leg.geometry.len() > 2, "densified: {}", leg.geometry.len());
    assert_eq!(reference.sar.as_ref().unwrap().uses, report.uses);
    // The reported leg was left out of the totals; the costed one is in.
    let pace = wayfarer_costing::profile_off_road_speed_mps(MobilityProfile::Wheeled);
    assert!((stretch.duration_s - stretch.distance_m / pace).abs() < 1e-9);
    assert!(costed.duration_s > reported.duration_s);
    // Chosen by total time, the costed join is no slower than the reported
    // one with its leg added (that join is among the candidates).
    let reported_leg = reported.sar.as_ref().unwrap().uses[0].added_cost_s;
    assert!(costed.duration_s <= (reported.duration_s + reported_leg) * (1.0 + 1e-9));
    assert_eq!(costed.geometry.first(), Some(&far));
    assert!(reported.off_network.is_none());
    // Matrices cost the leg too.
    let mut matrix =
        crate::RouteMatrixRequest::new(vec![far], vec![destination], MobilityProfile::Wheeled);
    matrix.options.sar = Some(sar(true));
    let cell = compact.matrix(matrix.clone()).cells[0].clone();
    assert!((cell.cost.unwrap() - costed.cost).abs() <= 1e-6 * costed.cost);
    assert!((cell.duration_s.unwrap() - costed.duration_s).abs() <= 1e-6 * costed.duration_s);
    assert_matrix_parity(&oracle.matrix(matrix.clone()), &compact.matrix(matrix));
}

/// A street 111 m north of the point across a road at ~55 m, and one 222 m
/// south on the point's own side, joined 555 m to the east past the end of
/// the road between. `between` edits the road between.
pub(super) fn barrier_graph(between: impl Fn(&mut RoutableWay)) -> RoadGraph {
    let (both, residential) = (DirectionalAccess::Both, RoadType::Residential);
    let mut road = way(
        1,
        (0.0005, -0.004),
        (0.0005, 0.004),
        10,
        11,
        RoadType::Motorway,
        both,
    );
    road.highway = Some("motorway".into());
    between(&mut road);
    small_graph(
        "barrier",
        vec![
            road,
            way(
                2,
                (0.001, -0.005),
                (0.001, 0.005),
                20,
                21,
                residential,
                both,
            ),
            way(
                3,
                (-0.002, -0.005),
                (-0.002, 0.005),
                30,
                31,
                residential,
                both,
            ),
            way(
                4,
                (0.001, 0.005),
                (-0.002, 0.005),
                21,
                31,
                residential,
                both,
            ),
        ],
    )
}

/// FEAT-X2a: an access stretch doesn't cross a motorway or a trunk motorroad
/// at ground level, so the point joins the street on its own side. A bridge,
/// a tunnel or a trunk road without `motorroad=yes` is no barrier. Engine and
/// oracle agree, routes and matrices alike, and the crossing candidates are
/// reported as rejected.
#[test]
fn access_legs_do_not_cross_motorways() {
    let point = GeoPoint::new(0.0, 0.0);
    let destination = GeoPoint::new(0.001, 0.003);
    let trunk = |motorroad: Option<&'static str>| {
        move |road: &mut RoutableWay| {
            road.highway = Some("trunk".into());
            road.motorroad = motorroad.map(Into::into);
        }
    };
    type Edit = Box<dyn Fn(&mut RoutableWay)>;
    let cases: [(&str, Edit, bool); 6] = [
        ("motorway", Box::new(|_| {}), true),
        (
            "motorway link",
            Box::new(|road| road.highway = Some("motorway_link".into())),
            true,
        ),
        ("trunk motorroad", Box::new(trunk(Some("yes"))), true),
        ("trunk", Box::new(trunk(None)), false),
        (
            "motorway bridge",
            Box::new(|road| road.has_bridge = true),
            false,
        ),
        (
            "motorway tunnel",
            Box::new(|road| road.has_tunnel = true),
            false,
        ),
    ];
    let dir = tempdir().unwrap();
    for (name, between, barrier) in cases {
        let reader = persist(
            &barrier_graph(between),
            &dir.path()
                .join(format!("barrier-{}.mrt", name.replace(' ', "-"))),
        );
        let (oracle, compact) = engines(&reader);
        for profile in [MobilityProfile::OnFoot, MobilityProfile::Wheeled] {
            let context = format!("{name}, {profile:?}");
            correlation_rejects_crossings(&compact, point, profile, barrier, &context);
            // A car may join the road between itself (a stretch may start or
            // end on a barrier, only not cross one), and drives along it.
            if profile == MobilityProfile::Wheeled {
                continue;
            }
            let expected = route(&oracle, point, destination, profile, with_access).unwrap();
            let actual = route(&compact, point, destination, profile, with_access).unwrap();
            assert!(
                (expected.cost - actual.cost).abs() <= 1e-4 * expected.cost,
                "{context}: {} vs {}",
                expected.cost,
                actual.cost
            );
            let join = actual.off_network.as_ref().unwrap().origin.clone().unwrap();
            let expected_lat = if barrier { -0.002 } else { 0.001 };
            assert!(
                (join.join_point.lat - expected_lat).abs() < 1e-6,
                "{context}: joins at {:?}",
                join.join_point
            );
            // A matrix cell is the same route.
            let mut matrix =
                crate::RouteMatrixRequest::new(vec![point], vec![destination], profile);
            matrix.options.off_network = Some(crate::access::RouteOffNetworkOptions::default());
            let cell = compact.matrix(matrix.clone()).cells[0].clone();
            assert!(
                (cell.cost.unwrap() - actual.cost).abs() <= 1e-6 * actual.cost,
                "{context}"
            );
            assert_matrix_parity(&oracle.matrix(matrix.clone()), &compact.matrix(matrix));
        }
    }
}

/// With costed access legs the correlator rejects the north street's two
/// edges when the road between is a barrier, and keeps them otherwise.
fn correlation_rejects_crossings(
    compact: &RoutingEngine,
    point: GeoPoint,
    profile: MobilityProfile,
    barrier: bool,
    context: &str,
) {
    let policy = crate::CorrelationPolicy {
        access: Some(crate::access::RouteOffNetworkOptions::default()),
        ..Default::default()
    };
    let search = crate::correlator::Correlator::new(compact.route_graph_view()).search_expanding(
        point,
        profile,
        crate::access::AccessRole::Origin,
        &policy,
        &Default::default(),
    );
    let crossed = search
        .rejected_candidates
        .iter()
        .filter(|rejected| {
            rejected.reason == crate::types::CorrelationRejectReason::AccessCrossesBarrier
        })
        .count();
    assert_eq!(crossed, if barrier { 2 } else { 0 }, "{context}");
    let north = search
        .candidates
        .iter()
        .filter(|candidate| (candidate.snapped_point.lat - 0.001).abs() < 1e-6)
        .count();
    assert_eq!(north, if barrier { 0 } else { 2 }, "{context}");
}

/// Access options out of bounds are invalid requests, for routes, matrices
/// and isochrones alike.
#[test]
fn access_leg_options_are_validated() {
    use crate::access::RouteOffNetworkOptions as Options;
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("access-validate.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    let invalid = [
        Options {
            max_radius_m: Some(0.0),
            ..Options::default()
        },
        Options {
            max_radius_m: Some(10_001.0),
            ..Options::default()
        },
        Options {
            max_radius_m: Some(f64::NAN),
            ..Options::default()
        },
        Options {
            max_candidates: Some(0),
            ..Options::default()
        },
        Options {
            max_candidates: Some(65),
            ..Options::default()
        },
        Options {
            pace_mps: Some(0.0),
            ..Options::default()
        },
        Options {
            pace_mps: Some(51.0),
            ..Options::default()
        },
        Options {
            cost_factor: Some(0.5),
            ..Options::default()
        },
        Options {
            cost_factor: Some(f64::INFINITY),
            ..Options::default()
        },
    ];
    let (a, b) = (GeoPoint::new(0.0016, 0.0042), GeoPoint::new(0.0039, 0.0029));
    for options in invalid {
        let mut request = LegRequest::new(a, b, MobilityProfile::OnFoot);
        request.options.off_network = Some(options.clone());
        let error = compact.route_leg(request).unwrap_err().error;
        assert!(
            matches!(error, crate::RouteError::InvalidRequest { .. }),
            "{options:?}: {error:?}"
        );
        let mut route = crate::RouteRequest::new(a, b, MobilityProfile::OnFoot);
        route.options.off_network = Some(options.clone());
        assert!(compact.route(route).is_err(), "{options:?}");
        let mut matrix = crate::RouteMatrixRequest::new(vec![a], vec![b], MobilityProfile::OnFoot);
        matrix.options.off_network = Some(options.clone());
        assert!(matrix.validate().is_err(), "{options:?}");
        let mut isochrone = grid_isochrone_request(MobilityProfile::OnFoot, [60.0, 120.0, 240.0]);
        isochrone.options.off_network = Some(options.clone());
        assert!(compact.isochrone(isochrone).is_err(), "{options:?}");
    }
    let valid = Options {
        max_radius_m: Some(10_000.0),
        max_candidates: Some(64),
        pace_mps: Some(1.0),
        cost_factor: Some(1.0),
        ..Options::default()
    };
    let mut request = LegRequest::new(a, b, MobilityProfile::OnFoot);
    request.options.off_network = Some(valid);
    assert!(compact.route_leg(request).is_ok());
}

/// The background warm-up returns at once; routes during it and after it are
/// those of a package without it, and once it ends the potentials and the
/// drive column's metric are built.
#[test]
fn a_background_warm_up_routes_as_without_it() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("grid.mrt");
    let plain = persist(&grid_graph(), &path);
    let points = [
        GeoPoint::new(0.00005, 0.0008),
        GeoPoint::new(0.0044, 0.0050),
        GeoPoint::new(0.0023, 0.0035),
    ];
    let legs = |engine: &RoutingEngine| {
        let mut costs = Vec::new();
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            for (origin, destination) in points.iter().zip(points.iter().rev()) {
                costs.push(
                    route(engine, *origin, *destination, profile, |_| {})
                        .map(|leg| (leg.cost.to_bits(), leg.distance_m.to_bits())),
                );
            }
        }
        costs
    };
    let expected = legs(&RoutingEngine::from_package(plain.package.clone()));
    assert!(expected.iter().any(Option::is_some));
    for memory in [
        RoutePackageMemoryProfile::Desktop,
        RoutePackageMemoryProfile::Mobile,
    ] {
        // Routed while the warm-up runs.
        let package = Arc::new(RoutingPackage::open_with_profile(&path, memory).unwrap());
        let warm_up = package.warm_up_in_background().expect("a thread");
        let engine = RoutingEngine::from_package(package.clone());
        assert_eq!(legs(&engine), expected, "{memory:?}");
        warm_up.wait();
        // Waited for first.
        let package = Arc::new(RoutingPackage::open_with_profile(&path, memory).unwrap());
        package.warm_up_in_background().expect("a thread").wait();
        let view = package.file.view();
        let potentials = package.cch.prepare(&view).expect("potentials");
        assert!(potentials.stats().column_count >= 1, "{memory:?}");
        assert_eq!(
            legs(&RoutingEngine::from_package(package.clone())),
            expected,
            "{memory:?}"
        );
    }
}
