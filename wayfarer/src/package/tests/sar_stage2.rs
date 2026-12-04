//! SAR stage 2: R5 `vehicle_on_paths` and width classes.

use super::sar_stage1::sar_option;
use super::*;

/// Where [`sar_path_grid_graph`]'s islands lie: streets reachable by car only
/// over paths.
const SAR_ISLAND_EAST_LNG: f64 = 0.0066;
const SAR_ISLAND_WEST_LNG: f64 = -0.0015;
const SAR_ISLAND_SOUTH_LAT: f64 = -0.0012;

/// [`grid_graph`] (residential streets, one footway) and, with `paths`,
/// three islands of streets that a car reaches only over paths:
///
/// - east: a footway 3 m wide from (2, 4), and a footway 1.5 m wide from
///   (4, 4);
/// - west: a path of unknown width from (2, 0), and steps from (1, 0);
/// - south: a cycleway 2.6 m wide (by `est_width`'s stand-in, `width`) from
///   (0, 2) that bicycles may use one way only and walkers not at all, so
///   its other direction is a SAR-only edge;
///
/// plus a diagonal pedestrian street of unknown width across the block
/// (1, 1)–(2, 2). Without `paths` the islands' streets are there but the
/// paths are not.
pub(super) fn sar_path_grid_graph(paths: bool) -> RoadGraph {
    let (lat, lng) = (GRID_LAT, GRID_LNG);
    let mut builder = RoadGraphBuilder::new("sar-path-grid");
    let grid_node = |row: usize, col: usize| 1_000 + (row * 10 + col) as i64;
    let mut way_id = 1;
    for row in 0..5 {
        for col in 0..5 {
            if col + 1 < 5 {
                let road_type = if row == 2 {
                    RoadType::Primary
                } else {
                    RoadType::Residential
                };
                builder.push_way(way(
                    way_id,
                    (lat[row], lng[col]),
                    (lat[row], lng[col + 1]),
                    grid_node(row, col),
                    grid_node(row, col + 1),
                    road_type,
                    DirectionalAccess::Both,
                ));
                way_id += 1;
            }
            if row + 1 < 5 {
                let road_type = if col == 3 && row == 1 {
                    RoadType::Path
                } else {
                    RoadType::Residential
                };
                builder.push_way(way(
                    way_id,
                    (lat[row], lng[col]),
                    (lat[row + 1], lng[col]),
                    grid_node(row, col),
                    grid_node(row + 1, col),
                    road_type,
                    DirectionalAccess::Both,
                ));
                way_id += 1;
            }
        }
    }
    let street = |id: i64, points: Vec<(f64, f64)>| RoutableWay {
        osm_way_id: id,
        points,
        road_type: RoadType::Residential,
        directional_access: DirectionalAccess::Both,
        highway: Some("residential".into()),
        ..Default::default()
    };
    let (east, west, south) = (
        SAR_ISLAND_EAST_LNG,
        SAR_ISLAND_WEST_LNG,
        SAR_ISLAND_SOUTH_LAT,
    );
    builder.push_way(street(
        500,
        vec![(lat[1], east), (lat[2], east), (lat[3], east)],
    ));
    builder.push_way(street(
        501,
        vec![(lat[1], west), (lat[2], west), (lat[3], west)],
    ));
    builder.push_way(street(
        502,
        vec![(south, lng[1]), (south, lng[2]), (south, lng[3])],
    ));
    if paths {
        let path = |id: i64, a: (f64, f64), b: (f64, f64), highway: &str, width: Option<&str>| {
            RoutableWay {
                osm_way_id: id,
                points: vec![a, b],
                road_type: RoadType::Path,
                directional_access: DirectionalAccess::Both,
                highway: Some(highway.into()),
                width: width.map(Into::into),
                ..Default::default()
            }
        };
        builder.push_way(path(
            600,
            (lat[2], lng[4]),
            (lat[2], east),
            "footway",
            Some("3"),
        ));
        builder.push_way(path(
            601,
            (lat[4], lng[4]),
            (lat[3], east),
            "footway",
            Some("1.5 m"),
        ));
        builder.push_way(path(602, (lat[2], lng[0]), (lat[2], west), "path", None));
        builder.push_way(path(
            603,
            (lat[1], lng[0]),
            (lat[1], west),
            "steps",
            Some("4"),
        ));
        builder.push_way(RoutableWay {
            foot: Some("no".into()),
            oneway_bicycle: Some("yes".into()),
            ..path(604, (0.0, lng[2]), (south, lng[2]), "cycleway", Some("2.6"))
        });
        builder.push_way(path(
            605,
            (lat[1], lng[1]),
            (lat[2], lng[2]),
            "pedestrian",
            None,
        ));
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

/// Grid points, then one on each island's street, then one on the wide
/// footway and one on the pedestrian street.
fn sar_path_grid_points() -> Vec<GeoPoint> {
    let (lat, lng) = (GRID_LAT, GRID_LNG);
    let mid = |a: f64, b: f64| (a + b) / 2.0;
    vec![
        GeoPoint::new(0.00004, mid(lng[0], lng[1])),
        GeoPoint::new(lat[4] - 0.00003, mid(lng[3], lng[4])),
        GeoPoint::new(mid(lat[2], lat[3]), lng[3] + 0.00003),
        GeoPoint::new(lat[3] + 0.00003, mid(lng[1], lng[2])),
        GeoPoint::new(mid(lat[1], lat[2]) + 0.0002, SAR_ISLAND_EAST_LNG + 0.00003),
        GeoPoint::new(mid(lat[1], lat[2]) + 0.0002, SAR_ISLAND_WEST_LNG - 0.00003),
        GeoPoint::new(SAR_ISLAND_SOUTH_LAT - 0.00003, mid(lng[1], lng[2])),
        GeoPoint::new(lat[2] + 0.00002, mid(lng[4], SAR_ISLAND_EAST_LNG)),
        GeoPoint::new(mid(lat[1], lat[2]) + 0.00002, mid(lng[1], lng[2])),
    ]
}

/// The R5 option sets the stage 2 tests run.
pub(super) fn sar_stage2_sets() -> Vec<(&'static str, crate::RouteSarOptions)> {
    [
        ("r5", r#"{"relaxations":{"vehicle_on_paths":{}}}"#),
        (
            "r5-unknown",
            r#"{"relaxations":{"vehicle_on_paths":{"unknown_width":"allow"}}}"#,
        ),
        (
            "r5-any-width-x4",
            r#"{"relaxations":{"vehicleOnPaths":{"minWidthM":0,"unknownWidth":"allow","factor":4}}}"#,
        ),
        (
            "r5-wide-footways",
            r#"{"relaxations":{"vehicle_on_paths":{"classes":["footway"],"min_width_m":3}}}"#,
        ),
        (
            "r1-r3-r5",
            r#"{"relaxations":{"legal_access":{},"turn_restrictions":{},"vehicle_on_paths":{"unknown_width":"allow"}}}"#,
        ),
    ]
    .into_iter()
    .map(|(name, json)| (name, sar_option(json)))
    .collect()
}

/// R5 against the reference oracle: routes (bidirectional and forward
/// only), matrices in every mode and isochrones have its costs. Paths stay
/// out of the stored Wheeled column, so an R5 column is bounded by
/// potentials of its own metric (paths at R5's minimum factor), and an R1
/// column by the stored column's.
#[test]
fn sar_vehicle_on_paths_matches_the_reference() {
    use super::search::patch::dijkstra;
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let reader = persist(&sar_path_grid_graph(true), &dir.path().join("sar2.mrt"));
    let (oracle, compact) = engines(&reader);
    let points = sar_path_grid_points();
    let mut compared = 0;
    let mut used = 0;
    for (name, sar) in sar_stage2_sets() {
        let configure = |request: &mut LegRequest| request.options.sar = Some(sar.clone());
        for origin in &points {
            for destination in &points {
                if origin == destination {
                    continue;
                }
                let context = format!("{name} {origin:?} -> {destination:?}");
                let expected = route(
                    &oracle,
                    *origin,
                    *destination,
                    MobilityProfile::Wheeled,
                    configure,
                );
                for forward_only in [false, true] {
                    dijkstra::force(forward_only);
                    let actual = route(
                        &compact,
                        *origin,
                        *destination,
                        MobilityProfile::Wheeled,
                        configure,
                    );
                    dijkstra::force(false);
                    assert_eq!(expected.is_some(), actual.is_some(), "{context}");
                    let (Some(expected), Some(actual)) = (&expected, actual) else {
                        continue;
                    };
                    assert!(
                        (actual.cost - expected.cost).abs() <= 1e-4 * expected.cost.max(1.0),
                        "{context} forward only {forward_only}: reference {} vs package {}",
                        expected.cost,
                        actual.cost
                    );
                    let report = actual.sar.as_ref().expect("a SAR report");
                    used += report
                        .uses
                        .iter()
                        .filter(|used| used.kind == crate::SarRelaxationKind::VehicleOnPaths)
                        .count();
                    compared += 1;
                }
            }
        }
        let mut request = crate::RouteMatrixRequest::new(
            points.clone(),
            points.clone(),
            MobilityProfile::Wheeled,
        );
        request.options.max_correlation_distance_m = 60;
        request.options.sar = Some(sar.clone());
        let reference = oracle.matrix(request.clone());
        for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
            test_mode::set(Some(mode));
            let actual = compact.matrix(request.clone());
            test_mode::set(None);
            assert_matrix_parity(&reference, &actual);
        }
        for origin in points.iter().skip(3).take(4) {
            let mut request = grid_isochrone_request(MobilityProfile::Wheeled, [20.0, 45.0, 90.0]);
            request.origin = *origin;
            request.options.sar = Some(sar.clone());
            let reference = oracle.isochrone(request.clone()).unwrap();
            let actual = compact.isochrone(request).unwrap();
            assert_isochrone_parity(&reference, &actual, &format!("{name} {origin:?}"));
        }
    }
    eprintln!("SAR stage 2 parity: {compared} routes, {used} vehicle_on_paths uses");
    assert!(used > 20, "{used}");
    let package = compact.package();
    let scale = |json: &str| {
        let key = super::columns::ColumnKey {
            profile: MobilityProfile::Wheeled,
            costing: crate::RouteCostingOptions::default().normalized(),
            allow_destination_only: true,
            sar: crate::sar::edge_relaxations(
                &crate::RouteOptions {
                    sar: Some(sar_option(json)),
                    ..Default::default()
                },
                MobilityProfile::Wheeled,
            ),
        };
        super::columns::derive_column(
            &package.view(),
            key,
            package.file().column_for(MobilityProfile::Wheeled),
        )
        .potential
    };
    // The stored column cannot use the paths: the profile's own metric
    // bounds R5.
    assert!(matches!(
        scale(r#"{"relaxations":{"vehicle_on_paths":{}}}"#),
        Some((super::columns::PotentialBase::Metric(_), _))
    ));
    let Some((super::columns::PotentialBase::Stored(_), legal)) =
        scale(r#"{"relaxations":{"legal_access":{}}}"#)
    else {
        panic!("the stored column bounds R1");
    };
    assert!(legal > 0.99 && legal <= 1.0, "{legal}");
}

/// Normal requests never use, nor snap onto, the paths R5 opens: Wheeled
/// routes and matrices on the grid with the paths cost exactly what they cost
/// without them (the islands stay unreachable by car).
#[test]
fn paths_opened_for_sar_leave_normal_requests_unchanged() {
    let dir = tempdir().unwrap();
    let with = persist(&sar_path_grid_graph(true), &dir.path().join("with.mrt"));
    let without = persist(&sar_path_grid_graph(false), &dir.path().join("without.mrt"));
    let (with, without) = (
        RoutingEngine::from_package(with.package.clone()),
        RoutingEngine::from_package(without.package.clone()),
    );
    let points = sar_path_grid_points();
    let profile = MobilityProfile::Wheeled;
    let mut routed = 0;
    for origin in &points {
        for destination in &points {
            if origin == destination {
                continue;
            }
            let context = format!("{origin:?} -> {destination:?}");
            let mut request = LegRequest::new(*origin, *destination, profile);
            request.options.max_correlation_distance_m = 60;
            let left = with.route_leg(request.clone());
            let right = without.route_leg(request);
            assert_eq!(
                left.is_ok(),
                right.is_ok(),
                "{context}: {left:?} vs {right:?}"
            );
            let (Ok(left), Ok(right)) = (left, right) else {
                continue;
            };
            assert_eq!(left.cost.to_bits(), right.cost.to_bits(), "{context}");
            assert_eq!(
                left.distance_m.to_bits(),
                right.distance_m.to_bits(),
                "{context}"
            );
            assert_eq!(
                left.origin.snapped_point, right.origin.snapped_point,
                "{context}"
            );
            assert_eq!(
                left.destination.snapped_point, right.destination.snapped_point,
                "{context}"
            );
            assert!(left.sar.is_none());
            routed += 1;
        }
    }
    // The grid points; the islands' are unreachable by car, the paths' too
    // far from a street.
    assert!(routed >= 12, "{routed}");
    assert_matrix_parity(
        &matrix(&with, points.clone(), points.clone(), profile),
        &matrix(&without, points.clone(), points.clone(), profile),
    );
}

/// R5 opens paths of the listed classes whose known width reaches
/// `min_width_m` (and of unknown width only with `unknown_width: allow`),
/// never steps, at its factor over the wheeled path cost, and reports each
/// stretch with its class, length, added cost and width confidence.
#[test]
fn vehicle_on_paths_filters_widths_and_reports_its_uses() {
    use crate::SarRelaxationKind as Kind;
    let dir = tempdir().unwrap();
    let graph = sar_path_grid_graph(true);
    let reader = persist(&graph, &dir.path().join("r5.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    let points = sar_path_grid_points();
    let (grid, east, west, south, on_footway, on_pedestrian) = (
        points[0], points[4], points[5], points[6], points[7], points[8],
    );
    let route_with = |origin: GeoPoint, destination: GeoPoint, sar: Option<&str>| {
        route(
            &compact,
            origin,
            destination,
            MobilityProfile::Wheeled,
            |request| request.options.sar = sar.map(sar_option),
        )
    };
    let uses = |result: &LegResult| {
        result
            .sar
            .as_ref()
            .unwrap()
            .uses
            .iter()
            .filter(|used| used.kind == Kind::VehicleOnPaths)
            .cloned()
            .collect::<Vec<_>>()
    };
    // The islands are unreachable by car without R5.
    for island in [east, west, south] {
        assert!(route_with(grid, island, None).is_none(), "{island:?}");
    }
    // Default R5 (≥ 2.5 m, unknown denied): the 3 m footway east, the 2.6 m
    // cycleway south in both directions (its return is SAR-only); neither
    // the unknown-width path nor the steps west.
    let r5 = Some(r#"{"relaxations":{"vehicle_on_paths":{}}}"#);
    let to_east = route_with(grid, east, r5).expect("east over the wide footway");
    let footway = uses(&to_east);
    assert_eq!(footway.len(), 1, "{footway:?}");
    assert_eq!(footway[0].legal_tag.as_deref(), Some("highway=footway"));
    assert_eq!(footway[0].osm_way_id, Some(600));
    assert!(footway[0].confidence.is_empty(), "{footway:?}");
    // The whole footway (167 m), within the route.
    assert!(footway[0].length_m > 160.0 && footway[0].length_m <= to_east.distance_m);
    // The footway costs the route ×3 its wheeled path cost: the use adds
    // two thirds of what the route pays for it.
    let totals = &to_east.sar.as_ref().unwrap().totals;
    let total = totals
        .iter()
        .find(|total| total.kind == Kind::VehicleOnPaths)
        .unwrap();
    assert_eq!(total.count, 1);
    assert!(total.added_cost_s > 0.0 && total.added_cost_s < to_east.cost);
    let x4 = route_with(
        grid,
        east,
        Some(r#"{"relaxations":{"vehicle_on_paths":{"factor":4}}}"#),
    )
    .unwrap();
    assert_eq!(x4.edge_ids, to_east.edge_ids);
    let added = |result: &LegResult| uses(result)[0].added_cost_s;
    // Added cost is (factor - 1) times the footway's wheeled cost.
    assert!((added(&x4) / added(&to_east) - 1.5).abs() < 1e-6);
    assert!((x4.cost - to_east.cost - added(&to_east) / 2.0).abs() < 1e-6 * x4.cost);
    let from_east = route_with(east, grid, r5).expect("back over the wide footway");
    assert_eq!(uses(&from_east).len(), 1);
    for (origin, destination) in [(grid, south), (south, grid)] {
        let crossed = route_with(origin, destination, r5).expect("the cycleway both ways");
        let cycleway = uses(&crossed);
        assert_eq!(cycleway[0].legal_tag.as_deref(), Some("highway=cycleway"));
    }
    assert!(route_with(grid, west, r5).is_none(), "unknown width denied");
    // The SAR-only return of the cycleway exists in the road graph.
    assert!(graph.graph.edge_references().any(|edge| {
        edge.weight().is_sar_only()
            && graph
                .shared_edge_info(edge.weight().shared_edge_info_id)
                .is_some_and(|info| info.attrs.highway.as_deref() == Some("cycleway"))
    }));
    // Unknown widths when allowed, reported as such; steps never.
    let allow = Some(r#"{"relaxations":{"vehicle_on_paths":{"unknown_width":"allow"}}}"#);
    let to_west = route_with(grid, west, allow).expect("west over the path");
    let path = uses(&to_west);
    assert_eq!(path.len(), 1, "{path:?}");
    assert_eq!(path[0].legal_tag.as_deref(), Some("highway=path"));
    assert_eq!(path[0].confidence, vec!["width unknown".to_string()]);
    assert_eq!(path[0].osm_way_id, Some(602));
    // The narrow footway (1.5 m) is never opened under the default minimum,
    // even when the wide one is blocked; with `min_width_m: 0` it is.
    let wide_edges = graph
        .graph
        .edge_references()
        .filter(|edge| {
            graph
                .shared_edge_info(edge.weight().shared_edge_info_id)
                .is_some_and(|info| info.osm_way_id == 600)
        })
        .map(|edge| edge.weight().edge_id)
        .collect::<Vec<_>>();
    let blocked = |sar: &str| {
        let mut request = LegRequest::new(grid, east, MobilityProfile::Wheeled);
        request.options.max_correlation_distance_m = 60;
        request.options.sar = Some(sar_option(sar));
        request.options.blocked_edge_ids = wide_edges.iter().copied().collect();
        compact.route_leg(request)
    };
    assert!(blocked(r#"{"relaxations":{"vehicle_on_paths":{"unknown_width":"allow"}}}"#).is_err());
    let narrow = blocked(r#"{"relaxations":{"vehicle_on_paths":{"min_width_m":0}}}"#)
        .expect("over the narrow footway");
    assert_eq!(uses(&narrow)[0].osm_way_id, Some(601));
    // Classes and widths filter: only footways of 3 m or more.
    let wide_footways =
        Some(r#"{"relaxations":{"vehicle_on_paths":{"classes":["footway"],"min_width_m":3}}}"#);
    assert!(route_with(grid, east, wide_footways).is_some());
    assert!(route_with(grid, south, wide_footways).is_none());
    // Correlation snaps onto a path only for R5, and only onto one it opens
    // (both points lie over 60 m from a street; a street within reach scores
    // above a path for a car).
    let snap = |point: GeoPoint, sar: Option<&str>| {
        route(&compact, point, grid, MobilityProfile::Wheeled, |request| {
            request.options.sar = sar.map(sar_option)
        })
    };
    assert!(snap(on_footway, None).is_none());
    let snapped = snap(on_footway, r5).expect("snaps onto the wide footway");
    assert!(snapped.origin.distance_m < 5.0);
    assert_eq!(uses(&snapped)[0].osm_way_id, Some(600));
    assert!(snap(on_pedestrian, r5).is_none(), "unknown width denied");
    let pedestrian = snap(on_pedestrian, allow).expect("snaps onto the pedestrian street");
    assert!(pedestrian.origin.distance_m < 5.0);
    assert_eq!(
        uses(&pedestrian)[0].legal_tag.as_deref(),
        Some("highway=pedestrian")
    );
    // The policy summary lists the effective R5 options.
    let summary = to_west.policy_summary.sar.as_ref().unwrap();
    assert_eq!(summary.vehicle_on_paths_factor, Some(3.0));
    assert_eq!(summary.vehicle_on_paths_min_width_m, Some(2.5));
    assert_eq!(
        summary.vehicle_on_paths_unknown_width,
        Some(crate::sar::SarUnknownWidth::Allow)
    );
}
