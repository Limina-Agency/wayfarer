//! SAR stage 0 and cost-lowering overlays

use super::derived_columns::{costing_grid_graph, isochrone_limits, utc_ms};
use super::overlays::grid_overlay;
use super::*;

/// SAR options with the `turn_restrictions` relaxation at `penalty_s`.
pub(super) fn sar_turn_restrictions(penalty_s: f64) -> crate::RouteSarOptions {
    let mut sar = crate::RouteSarOptions::default();
    sar.relaxations.turn_restrictions = Some(crate::sar::SarTurnRestrictions { penalty_s });
    sar
}

/// [`grid_graph`] with random simple and complex restrictions for wheeled
/// vehicles, some overlapping (from `package_searches_are_exact_under_random_complex_restrictions`).
pub(super) fn randomly_restricted_grid(seed: u64) -> RoadGraph {
    let mut graph = grid_graph();
    let mut out = std::collections::BTreeMap::<i64, Vec<(i64, u64)>>::new();
    for edge in graph.graph.edge_references() {
        let (Some(from), Some(to)) = (
            graph.graph.node(edge.source()).source_node_id,
            graph.graph.node(edge.target()).source_node_id,
        ) else {
            continue;
        };
        out.entry(from)
            .or_default()
            .push((to, edge.weight().edge_id));
    }
    let nodes = out.keys().copied().collect::<Vec<_>>();
    let mut seed = seed;
    let mut below = |bound: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % bound as u64) as usize
    };
    let mut restrictions = Vec::new();
    while restrictions.len() < 40 {
        let mut node = nodes[below(nodes.len())];
        let mut walk = Vec::new();
        for _ in 0..2 + below(3) {
            let Some(next) = out.get(&node).filter(|next| !next.is_empty()) else {
                break;
            };
            let (to, edge) = next[below(next.len())];
            walk.push(edge);
            node = to;
        }
        if walk.len() < 2 {
            continue;
        }
        let index = restrictions.len() as i64;
        restrictions.push(if walk.len() == 2 && index % 2 == 0 {
            ResolvedEdgeRestriction::Simple {
                relation_id: 2_000 + index,
                restriction: "no_left_turn".into(),
                from_edge_id: walk[0],
                to_edge_id: walk[1],
                via_node_id: 0,
                osm_mode_mask: OsmMode::MOTOR_VEHICLE,
                mobility_mode_mask: MobilityMode::WHEELED,
            }
        } else {
            ResolvedEdgeRestriction::Complex {
                relation_id: 2_000 + index,
                restriction: "no_straight_on".into(),
                from_edge_id: walk[0],
                to_edge_id: walk[walk.len() - 1],
                via_edge_ids: walk[1..walk.len() - 1].to_vec(),
                osm_mode_mask: OsmMode::MOTOR_VEHICLE,
                mobility_mode_mask: MobilityMode::WHEELED,
            }
        });
    }
    graph.set_resolved_restrictions(restrictions);
    graph
}

/// R3: with restrictions as penalties, every package search (routes in both
/// directions and forward only, overlay routes, matrices in every mode,
/// isochrones) costs exactly what the reference does, with labels per path
/// context. A penalised route is never cheaper than the same route with no
/// restrictions at all, nor dearer than with them banned.
#[test]
fn sar_restriction_penalties_match_the_reference() {
    use super::search::patch::dijkstra;
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let graph = randomly_restricted_grid(0x51a7_e5ed_0bad_cafe);
    let reader = persist(&graph, &dir.path().join("sar-grid.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    let exact = reader.reference().with_path_context(4);
    let mut free_graph = graph.clone();
    free_graph.set_resolved_restrictions(Vec::new());
    let free = persist(&free_graph, &dir.path().join("free-grid.mrt"));
    let free = RoutingEngine::from_package(free.package.clone());
    let overlay = grid_overlay(&graph);
    let points = grid_points()
        .into_iter()
        .chain(many_grid_targets().into_iter().step_by(7))
        .collect::<Vec<_>>();
    let (mut compared, mut penalised) = (0, 0);
    for penalty in [0.0, 7.5, 60.0] {
        for with_overlay in [false, true] {
            let configure = |request: &mut LegRequest| {
                request.options.sar = Some(sar_turn_restrictions(penalty));
                if with_overlay {
                    request.options.dynamic_overlay = Some(overlay.clone());
                }
            };
            for origin in &points {
                for destination in &points {
                    if origin == destination {
                        continue;
                    }
                    let context = format!(
                        "penalty {penalty} overlay {with_overlay} {origin:?} -> {destination:?}"
                    );
                    let expected = route(
                        &exact,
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
                            "{context} forward only {forward_only}: exact {} vs package {}",
                            expected.cost,
                            actual.cost
                        );
                        // The report charges what the search did.
                        let report = actual.sar.as_ref().expect("a SAR report");
                        let charged = report
                            .uses
                            .iter()
                            .filter(|used| used.kind == crate::SarRelaxationKind::TurnRestrictions)
                            .count();
                        penalised += usize::from(charged > 0 && penalty > 0.0);
                        compared += 1;
                    }
                    if with_overlay {
                        continue;
                    }
                    // Reported costs leave out approach costs, so only routes
                    // between the same candidates compare.
                    let same_ends = |left: &LegResult, right: &LegResult| {
                        left.origin.edge_id == right.origin.edge_id
                            && left.origin.fraction_along_edge == right.origin.fraction_along_edge
                            && left.destination.edge_id == right.destination.edge_id
                            && left.destination.fraction_along_edge
                                == right.destination.fraction_along_edge
                    };
                    let Some(expected) = expected else {
                        continue;
                    };
                    if let Some(unrestricted) = route(
                        &free,
                        *origin,
                        *destination,
                        MobilityProfile::Wheeled,
                        |_| {},
                    ) && same_ends(&expected, &unrestricted)
                    {
                        assert!(
                            expected.cost >= unrestricted.cost - 1e-6 * unrestricted.cost.max(1.0),
                            "{context}: a relaxation lowered the cost"
                        );
                        if penalty == 0.0 {
                            assert!(
                                (expected.cost - unrestricted.cost).abs()
                                    <= 1e-6 * unrestricted.cost.max(1.0),
                                "{context}"
                            );
                        }
                    }
                    if let Some(banned) = route(
                        &exact,
                        *origin,
                        *destination,
                        MobilityProfile::Wheeled,
                        |_| {},
                    ) && same_ends(&expected, &banned)
                    {
                        assert!(
                            expected.cost <= banned.cost + 1e-6 * banned.cost.max(1.0),
                            "{context}: penalised {} vs banned {}",
                            expected.cost,
                            banned.cost
                        );
                    }
                }
            }
            let mut request = crate::RouteMatrixRequest::new(
                grid_points(),
                many_grid_targets(),
                MobilityProfile::Wheeled,
            );
            request.options.max_correlation_distance_m = 60;
            request.options.sar = Some(sar_turn_restrictions(penalty));
            if with_overlay {
                request.options.dynamic_overlay = Some(overlay.clone());
            }
            let reference = exact.matrix(request.clone());
            for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
                test_mode::set(Some(mode));
                let actual = compact.matrix(request.clone());
                test_mode::set(None);
                assert_matrix_parity(&reference, &actual);
            }
        }
        for origin in grid_points() {
            let mut request = grid_isochrone_request(MobilityProfile::Wheeled, [20.0, 45.0, 90.0]);
            request.origin = origin;
            request.options.sar = Some(sar_turn_restrictions(penalty));
            let reference = exact.isochrone(request.clone()).unwrap();
            let actual = compact.isochrone(request).unwrap();
            assert_isochrone_parity(
                &reference,
                &actual,
                &format!("penalty {penalty} {origin:?}"),
            );
        }
    }
    eprintln!("SAR restriction parity: {compared} routes, {penalised} charged a penalty");
    assert!(compared > 500, "{compared}");
    assert!(penalised > 20, "{penalised}");
}

/// A turn ban that forces a detour: banned, the route detours; under R3 it
/// takes the turn for the penalty when that is cheaper, reports it, and
/// costs exactly the unrestricted route plus the penalty.
#[test]
fn sar_route_takes_a_restricted_turn_for_its_penalty_and_reports_it() {
    let dir = tempdir().unwrap();
    let mut graph = grid_graph();
    // From (2,1)->(2,2) (primary) the left turn north to (1,2) is banned.
    let from = grid_edge(&graph, (2, 1), (2, 2));
    let to = grid_edge(&graph, (2, 2), (1, 2));
    graph.set_resolved_restrictions(vec![ResolvedEdgeRestriction::Simple {
        relation_id: 7,
        restriction: "no_left_turn".into(),
        from_edge_id: from,
        to_edge_id: to,
        via_node_id: 0,
        osm_mode_mask: OsmMode::MOTOR_VEHICLE,
        mobility_mode_mask: MobilityMode::WHEELED,
    }]);
    let reader = persist(&graph, &dir.path().join("turn.mrt"));
    let (oracle, compact) = engines(&reader);
    let origin = GeoPoint::new(GRID_LAT[2], (GRID_LNG[0] + GRID_LNG[1]) / 2.0);
    let destination = GeoPoint::new((GRID_LAT[1] + GRID_LAT[2]) / 2.0, GRID_LNG[2]);
    let banned = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        |_| {},
    )
    .unwrap();
    assert!(
        !banned.edge_ids.windows(2).any(|pair| pair == [from, to]),
        "the ban holds"
    );
    assert!(banned.sar.is_none());
    for penalty in [1.0, 5.0] {
        let relaxed = route(
            &compact,
            origin,
            destination,
            MobilityProfile::Wheeled,
            |request| {
                request.options.sar = Some(sar_turn_restrictions(penalty));
            },
        )
        .unwrap();
        let reference = route(
            &oracle,
            origin,
            destination,
            MobilityProfile::Wheeled,
            |request| {
                request.options.sar = Some(sar_turn_restrictions(penalty));
            },
        )
        .unwrap();
        assert!((relaxed.cost - reference.cost).abs() < 1e-6 * relaxed.cost.max(1.0));
        assert!(
            relaxed.edge_ids.windows(2).any(|pair| pair == [from, to]),
            "penalty {penalty}: takes the turn"
        );
        assert!(relaxed.cost < banned.cost);
        let report = relaxed.sar.as_ref().unwrap();
        assert_eq!(
            report.enabled,
            vec![crate::SarRelaxationKind::TurnRestrictions]
        );
        assert_eq!(report.uses.len(), 1, "{report:?}");
        let used = &report.uses[0];
        assert_eq!(used.kind, crate::SarRelaxationKind::TurnRestrictions);
        assert_eq!(used.edge_ids, vec![from, to]);
        assert_eq!(used.added_cost_s, penalty);
        assert_eq!(used.legal_tag.as_deref(), Some("type=restriction"));
        assert_eq!(report.totals[0].count, 1);
        assert_eq!(
            relaxed
                .policy_summary
                .sar
                .as_ref()
                .unwrap()
                .turn_restriction_penalty_s,
            Some(penalty)
        );
        // The route without the restriction, plus the penalty.
        let mut free_graph = graph.clone();
        free_graph.set_resolved_restrictions(Vec::new());
        let free = persist(&free_graph, &dir.path().join(format!("free-{penalty}.mrt")));
        let free = RoutingEngine::from_package(free.package.clone());
        let unrestricted =
            route(&free, origin, destination, MobilityProfile::Wheeled, |_| {}).unwrap();
        assert_eq!(unrestricted.edge_ids, relaxed.edge_ids);
        assert!((relaxed.cost - unrestricted.cost - penalty).abs() < 1e-4);
    }
    // A penalty dearer than the detour keeps the detour.
    let detour = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        |request| {
            request.options.sar = Some(sar_turn_restrictions(10_000.0));
        },
    )
    .unwrap();
    assert_eq!(detour.edge_ids, banned.edge_ids);
    assert!(detour.sar.as_ref().unwrap().uses.is_empty());
}

/// Discounts (multipliers in (0, 1), whole and ranged) and speed overrides
/// (whole and ranged) are costed exactly: routes, matrices and isochrones
/// equal the reference's, and they are cheaper than without.
#[test]
fn discounts_and_speed_overrides_are_costed_exactly() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("discount.mrt"));
    let (oracle, compact) = engines(&reader);
    let configure = |options: &mut crate::RouteOptions| {
        for (from, to, multiplier) in [
            ((0, 1), (0, 2), 0.25),
            ((0, 2), (0, 3), 0.25),
            ((1, 2), (2, 2), 0.6),
            ((2, 2), (1, 2), 0.6),
        ] {
            options
                .edge_cost_multipliers
                .insert(grid_edge(&graph, from, to), multiplier);
        }
        // Overlapping discount ranges multiply.
        for (start, end, multiplier) in [(0.0, 1.0, 0.5), (0.2, 0.9, 0.5)] {
            options
                .edge_cost_multiplier_ranges
                .push(crate::RouteEdgeCostMultiplierRange {
                    edge_id: grid_edge(&graph, (3, 0), (3, 1)),
                    start_fraction: start,
                    end_fraction: end,
                    multiplier,
                });
        }
        options
            .edge_speed_overrides
            .insert(grid_edge(&graph, (4, 0), (4, 1)), 120.0);
        options
            .edge_speed_overrides
            .insert(grid_edge(&graph, (4, 1), (4, 2)), 120.0);
        options
            .edge_speed_override_ranges
            .push(crate::RouteEdgeSpeedOverrideRange {
                edge_id: grid_edge(&graph, (2, 3), (2, 4)),
                start_fraction: 0.0,
                end_fraction: 0.5,
                speed_kph: 100.0,
            });
        // A slow speed override is dearer, and a slow-go factor stays
        // cost-only.
        options
            .edge_speed_overrides
            .insert(grid_edge(&graph, (1, 0), (1, 1)), 5.0);
        options
            .edge_cost_multipliers
            .insert(grid_edge(&graph, (3, 3), (3, 4)), 3.0);
    };
    let points = grid_points();
    let (mut cheaper, mut compared) = (0, 0);
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in &points {
            for destination in &points {
                if origin == destination {
                    continue;
                }
                let plain = route(&compact, *origin, *destination, profile, |_| {});
                let expected = route(&oracle, *origin, *destination, profile, |request| {
                    configure(&mut request.options)
                });
                let actual = route(&compact, *origin, *destination, profile, |request| {
                    configure(&mut request.options)
                });
                assert_eq!(expected.is_some(), actual.is_some());
                let (Some(expected), Some(actual)) = (expected, actual) else {
                    continue;
                };
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                assert!(
                    (actual.cost - expected.cost).abs() <= 1e-4 * expected.cost.max(1.0),
                    "{context}: reference {} vs package {}",
                    expected.cost,
                    actual.cost
                );
                assert!(
                    (actual.duration_s - expected.duration_s).abs()
                        <= 1e-3 * expected.duration_s.max(1.0),
                    "{context}: duration reference {} vs package {}",
                    expected.duration_s,
                    actual.duration_s
                );
                // The legs' durations add up to the route's.
                let leg_duration = actual.legs[0]
                    .edges
                    .iter()
                    .map(|edge| edge.duration_s + edge.junction_delay_s)
                    .sum::<f64>();
                assert!(
                    (leg_duration - actual.duration_s).abs() <= 1e-3 * actual.duration_s.max(1.0),
                    "{context}: legs {leg_duration} vs route {}",
                    actual.duration_s
                );
                compared += 1;
                if let Some(plain) = plain
                    && actual.cost < plain.cost - 1e-6
                {
                    cheaper += 1;
                }
            }
        }
        let mut request = crate::RouteMatrixRequest::new(points.clone(), points.clone(), profile);
        request.options.max_correlation_distance_m = 60;
        configure(&mut request.options);
        assert_matrix_parity(&oracle.matrix(request.clone()), &compact.matrix(request));
        let mut request = grid_isochrone_request(profile, isochrone_limits(profile));
        configure(&mut request.options);
        assert_isochrone_parity(
            &oracle.isochrone(request.clone()).unwrap(),
            &compact.isochrone(request).unwrap(),
            &format!("{profile:?} discounts"),
        );
    }
    assert!(compared > 40, "{compared}");
    assert!(cheaper > 10, "{cheaper}");
}

/// An opened edge is usable by a profile its access excludes (the grid's
/// footway, for wheeled), costed by the profile's own model, in routes,
/// matrices and isochrones alike; a block still wins.
#[test]
fn opened_edges_admit_the_profile() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("open.mrt"));
    let (oracle, compact) = engines(&reader);
    let footway = [
        grid_edge(&graph, (1, 3), (2, 3)),
        grid_edge(&graph, (2, 3), (1, 3)),
    ];
    let origin = GeoPoint::new(GRID_LAT[1], (GRID_LNG[3] + GRID_LNG[4]) / 2.0);
    let destination = GeoPoint::new(GRID_LAT[2], (GRID_LNG[2] + GRID_LNG[3]) / 2.0);
    let plain = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        |_| {},
    )
    .unwrap();
    assert!(!plain.edge_ids.iter().any(|edge| footway.contains(edge)));
    // Opened at 30 km/h and discounted: a footway costs a car far more than
    // its time (the wheeled path factor).
    let open_options = |options: &mut crate::RouteOptions| {
        options.opened_edge_ids.extend(footway);
        options.edge_speed_overrides.insert(footway[0], 30.0);
        options.edge_cost_multipliers.insert(footway[0], 0.02);
    };
    let open = |request: &mut LegRequest| open_options(&mut request.options);
    let opened = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        open,
    )
    .unwrap();
    let reference = route(&oracle, origin, destination, MobilityProfile::Wheeled, open).unwrap();
    assert!(
        opened.edge_ids.contains(&footway[0]),
        "{:?}",
        opened.edge_ids
    );
    assert_eq!(opened.edge_ids, reference.edge_ids);
    assert!((opened.cost - reference.cost).abs() < 1e-4 * opened.cost);
    assert!((opened.duration_s - reference.duration_s).abs() < 1e-3 * opened.duration_s);
    assert!(opened.cost < plain.cost);
    // An opened footway is reported as an overlay use, not as qualified
    // access of the class.
    assert!(
        opened
            .qualified_access
            .iter()
            .all(|entry| !entry.edge_ids.contains(&footway[0]))
    );
    let blocked = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        |request| {
            open(request);
            request.options.blocked_edge_ids.insert(footway[0]);
        },
    )
    .unwrap();
    assert!(!blocked.edge_ids.contains(&footway[0]));
    let points = vec![origin, destination, grid_points()[2]];
    let mut request =
        crate::RouteMatrixRequest::new(points.clone(), points, MobilityProfile::Wheeled);
    request.options.max_correlation_distance_m = 60;
    open_options(&mut request.options);
    assert_matrix_parity(&oracle.matrix(request.clone()), &compact.matrix(request));
    let mut request = grid_isochrone_request(MobilityProfile::Wheeled, [20.0, 45.0, 90.0]);
    open_options(&mut request.options);
    let actual = compact.isochrone(request.clone()).unwrap();
    assert_isochrone_parity(&oracle.isochrone(request).unwrap(), &actual, "opened");
    assert!(
        actual
            .buckets
            .iter()
            .any(|bucket| bucket.edge_ids.contains(&footway[0]))
    );
}

/// R6: an active conditional closure (`access=no @ (Mo-Fr 07:00-09:00)` on
/// the costing grid) closes its edges at a time inside the window; the SAR
/// `conditional` relaxation opens them again at their unconditional cost,
/// reports each closure it ignored, and matches the reference.
#[test]
fn sar_ignores_conditional_closures_and_reports_them() {
    let dir = tempdir().unwrap();
    let graph = costing_grid_graph();
    let reader = persist(&graph, &dir.path().join("conditional.mrt"));
    let (oracle, compact) = engines(&reader);
    // Tuesday 2026-10-06, 08:00 UTC: inside the window.
    let closed_at = utc_ms(6, 8);
    let conditional = |options: &mut crate::RouteOptions| {
        let mut sar = crate::RouteSarOptions::default();
        sar.relaxations.conditional = Some(crate::sar::SarConditional { ignore: true });
        options.sar = Some(sar);
    };
    let points = grid_points();
    let (mut compared, mut reported) = (0, 0);
    for origin in &points {
        for destination in &points {
            if origin == destination {
                continue;
            }
            let at = |options: &mut crate::RouteOptions| {
                options.costing.conditional_restriction_eval_at_ms = Some(closed_at);
            };
            let open = route(
                &compact,
                *origin,
                *destination,
                MobilityProfile::Wheeled,
                |_| {},
            );
            let closed = route(
                &compact,
                *origin,
                *destination,
                MobilityProfile::Wheeled,
                |r| at(&mut r.options),
            );
            let relaxed = route(
                &compact,
                *origin,
                *destination,
                MobilityProfile::Wheeled,
                |r| {
                    at(&mut r.options);
                    conditional(&mut r.options);
                },
            );
            let reference = route(
                &oracle,
                *origin,
                *destination,
                MobilityProfile::Wheeled,
                |r| {
                    at(&mut r.options);
                    conditional(&mut r.options);
                },
            );
            assert_eq!(relaxed.is_some(), reference.is_some());
            let (Some(relaxed), Some(reference)) = (relaxed, reference) else {
                continue;
            };
            assert!((relaxed.cost - reference.cost).abs() <= 1e-4 * relaxed.cost.max(1.0));
            // Ignoring the closures routes as at a time outside them.
            let open = open.expect("routes without the closure");
            assert!((relaxed.cost - open.cost).abs() <= 1e-4 * open.cost.max(1.0));
            if let Some(closed) = closed {
                assert!(relaxed.cost <= closed.cost + 1e-6 * closed.cost.max(1.0));
            }
            let report = relaxed.sar.as_ref().unwrap();
            for used in &report.uses {
                assert_eq!(used.kind, crate::SarRelaxationKind::Conditional);
                assert_eq!(
                    used.legal_tag.as_deref(),
                    Some("access=no @ (Mo-Fr 07:00-09:00)")
                );
                assert!(used.length_m > 0.0);
                reported += 1;
            }
            compared += 1;
        }
    }
    assert!(compared > 10, "{compared}");
    assert!(reported > 0, "no route crossed a closure");
}

/// An 8 x 8 grid of residential streets, 200 m apart: large enough for the
/// widened correlation search, which only keeps candidates in components of
/// at least 50 nodes.
pub(super) fn large_grid_graph() -> RoadGraph {
    let node = |row: usize, col: usize| 5_000 + (row * 10 + col) as i64;
    let at = |row: usize, col: usize| (row as f64 * 0.0018, col as f64 * 0.0018);
    let mut builder = RoadGraphBuilder::new("large-grid");
    let mut way_id = 1;
    for row in 0..8 {
        for col in 0..8 {
            for (next_row, next_col) in [(row, col + 1), (row + 1, col)] {
                if next_row < 8 && next_col < 8 {
                    builder.push_way(way(
                        way_id,
                        at(row, col),
                        at(next_row, next_col),
                        node(row, col),
                        node(next_row, next_col),
                        RoadType::Residential,
                        DirectionalAccess::Both,
                    ));
                    way_id += 1;
                }
            }
        }
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

/// R7: an endpoint far off the road network has no candidate; with the
/// `off_network` relaxation it snaps up to `max_leg_m` away, and the
/// straight-line leg is reported with its off-road time.
#[test]
fn sar_off_network_legs_reach_far_endpoints_and_are_reported() {
    let dir = tempdir().unwrap();
    let reader = persist(&large_grid_graph(), &dir.path().join("off-network.mrt"));
    let (oracle, compact) = engines(&reader);
    // About 1.4 km south of the grid's south-west corner.
    let far = GeoPoint::new(-0.0125, 0.0);
    let destination = GeoPoint::new(0.0063, 0.0072);
    let error = compact
        .route_leg(LegRequest::new(far, destination, MobilityProfile::Wheeled))
        .unwrap_err()
        .error;
    assert!(error.is_no_candidate(), "{error:?}");
    let off_network = |request: &mut LegRequest| {
        let mut sar = crate::RouteSarOptions::default();
        sar.relaxations.off_network = Some(crate::sar::SarOffNetwork {
            max_leg_m: 2_000.0,
            costed: false,
        });
        request.options.sar = Some(sar);
    };
    let mut request = LegRequest::new(far, destination, MobilityProfile::Wheeled);
    off_network(&mut request);
    let routed = compact.route_leg(request.clone()).unwrap();
    let reference = oracle.route_leg(request).unwrap();
    assert!((routed.cost - reference.cost).abs() <= 1e-4 * routed.cost);
    let report = routed.sar.as_ref().unwrap();
    assert_eq!(report.uses.len(), 1, "{report:?}");
    let leg = &report.uses[0];
    assert_eq!(leg.kind, crate::SarRelaxationKind::OffNetwork);
    assert!(
        (1_300.0..1_500.0).contains(&leg.length_m),
        "{}",
        leg.length_m
    );
    assert_eq!(leg.geometry[0], far);
    assert_eq!(leg.geometry[1], routed.origin.snapped_point);
    let pace = wayfarer_costing::profile_off_road_speed_mps(MobilityProfile::Wheeled);
    assert!((leg.added_cost_s - leg.length_m / pace).abs() < 1e-6);
    assert_eq!(report.totals[0].kind, crate::SarRelaxationKind::OffNetwork);
    assert_eq!(reference.sar.as_ref().unwrap().uses, report.uses);
    // A reach shorter than the leg still fails.
    let mut request = LegRequest::new(far, destination, MobilityProfile::Wheeled);
    let mut sar = crate::RouteSarOptions::default();
    sar.relaxations.off_network = Some(crate::sar::SarOffNetwork {
        max_leg_m: 1_200.0,
        costed: false,
    });
    request.options.sar = Some(sar);
    assert!(
        compact
            .route_leg(request)
            .unwrap_err()
            .error
            .is_no_candidate()
    );
    // Matrices and isochrones correlate the same way.
    let mut matrix =
        crate::RouteMatrixRequest::new(vec![far], vec![destination], MobilityProfile::Wheeled);
    let plain_cell = compact.matrix(matrix.clone()).cells[0].clone();
    assert_eq!(plain_cell.status, crate::RouteMatrixCellStatus::NoCandidate);
    let mut sar = crate::RouteSarOptions::default();
    sar.relaxations.off_network = Some(crate::sar::SarOffNetwork::default());
    matrix.options.sar = Some(sar.clone());
    let cell = compact.matrix(matrix).cells[0].clone();
    assert_eq!(cell.status, crate::RouteMatrixCellStatus::Reachable);
    assert!((cell.cost.unwrap() - routed.cost).abs() <= 1e-4 * routed.cost);
    let mut isochrone = grid_isochrone_request(MobilityProfile::Wheeled, [20.0, 45.0, 90.0]);
    isochrone.origin = far;
    isochrone.options.max_correlation_distance_m = 75;
    assert!(compact.isochrone(isochrone.clone()).is_err());
    isochrone.options.sar = Some(sar);
    assert!(compact.isochrone(isochrone).is_ok());
}

/// The package carries SAR data, path and width classes included: every
/// relaxation is available at the package's minimum factors. SAR needs a
/// vehicle profile, and `vehicle_on_paths` the Wheeled one: elsewhere it
/// fails with `SarUnavailable` (routes, matrices, isochrones). A surcharge
/// below the package minimum is an invalid request.
#[test]
fn sar_relaxations_fail_typed() {
    use crate::SarRelaxationKind as Kind;
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("sar-errors.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    let capability = compact.package().sar_capability();
    assert!(capability.unavailable.is_empty());
    assert_eq!(capability.available, Kind::ALL.to_vec());
    assert_eq!(capability.reason, None);
    assert_eq!(capability.legal_access_min_factor, Some(1.2));
    assert_eq!(capability.wrong_way_min_factor, Some(2.0));
    assert_eq!(capability.vehicle_on_paths_min_factor, Some(3.0));
    let points = grid_points();
    let kind = Kind::VehicleOnPaths;
    let mut sar = sar_turn_restrictions(60.0);
    sar.relaxations.vehicle_on_paths = Some(Default::default());
    let mut request = LegRequest::new(points[0], points[1], MobilityProfile::Emergency);
    request.options.sar = Some(sar.clone());
    assert_eq!(
        compact.route_leg(request).unwrap_err().error,
        crate::RouteError::SarUnavailable { relaxation: kind }
    );
    let mut matrix =
        crate::RouteMatrixRequest::new(points.clone(), points.clone(), MobilityProfile::Emergency);
    matrix.options.sar = Some(sar.clone());
    let cells = compact.matrix(matrix).cells;
    assert!(cells.iter().all(|cell| {
        cell.status == crate::RouteMatrixCellStatus::Failed
            && cell.failure_reason.as_deref() == Some(&format!("sar_unavailable:{kind}"))
    }));
    let mut isochrone = grid_isochrone_request(MobilityProfile::Emergency, [20.0, 45.0, 90.0]);
    isochrone.options.sar = Some(sar);
    assert_eq!(
        compact.isochrone(isochrone).unwrap_err(),
        crate::RouteError::SarUnavailable { relaxation: kind }
    );
    // Surcharges below the package minimum, and R1 values that deny nothing,
    // are invalid requests.
    let below = |configure: fn(&mut crate::RouteSarRelaxations)| {
        let mut sar = crate::RouteSarOptions::default();
        configure(&mut sar.relaxations);
        let mut request = LegRequest::new(points[0], points[1], MobilityProfile::Wheeled);
        request.options.sar = Some(sar);
        compact.route_leg(request).unwrap_err().error
    };
    let minimum = crate::RouteError::InvalidRequest {
        reason: "sar surcharge below package minimum",
    };
    assert_eq!(
        below(|r| {
            r.legal_access = Some(crate::sar::SarLegalAccess {
                factor: 1.1,
                ..Default::default()
            })
        }),
        minimum
    );
    assert_eq!(
        below(|r| {
            r.wrong_way = Some(crate::sar::SarWrongWay {
                factor: 1.5,
                entry_s: 30.0,
            })
        }),
        minimum
    );
    assert_eq!(
        below(|r| {
            r.barriers = Some(crate::sar::SarBarriers {
                gate_s: -1.0,
                ..Default::default()
            })
        }),
        minimum
    );
    assert_eq!(
        below(|r| {
            r.vehicle_on_paths = Some(crate::sar::SarVehicleOnPaths {
                factor: 2.9,
                ..Default::default()
            })
        }),
        minimum
    );
    assert_eq!(
        below(|r| {
            r.vehicle_on_paths = Some(crate::sar::SarVehicleOnPaths {
                classes: vec!["footway".into(), "steps".into()],
                ..Default::default()
            })
        }),
        crate::RouteError::InvalidRequest {
            reason: "sar vehicle_on_paths class is not a drivable path class"
        }
    );
    assert_eq!(
        below(|r| {
            r.vehicle_on_paths = Some(crate::sar::SarVehicleOnPaths {
                min_width_m: f64::NAN,
                ..Default::default()
            })
        }),
        crate::RouteError::InvalidRequest {
            reason: "sar vehicle_on_paths min_width_m"
        }
    );
    assert_eq!(
        below(|r| {
            r.legal_access = Some(crate::sar::SarLegalAccess {
                values: vec!["permissive".into()],
                factor: 1.2,
            })
        }),
        crate::RouteError::InvalidRequest {
            reason: "sar legal_access value is not a denying access value"
        }
    );
    let invalid = |configure: fn(&mut LegRequest)| {
        let mut request = LegRequest::new(points[0], points[1], MobilityProfile::Wheeled);
        configure(&mut request);
        compact.route_leg(request).unwrap_err().error
    };
    assert_eq!(
        invalid(|request| request.options.sar = Some(sar_turn_restrictions(-1.0))),
        crate::RouteError::InvalidRequest {
            reason: "sar surcharge below package minimum"
        }
    );
    assert_eq!(
        invalid(|request| {
            request.profile = MobilityProfile::OnFoot;
            request.options.sar = Some(sar_turn_restrictions(60.0));
        }),
        crate::RouteError::InvalidRequest {
            reason: "sar requires a vehicle profile"
        }
    );
    for profile in [MobilityProfile::Emergency, MobilityProfile::Tracked] {
        let mut request = LegRequest::new(points[0], points[1], profile);
        request.options.sar = Some(sar_turn_restrictions(60.0));
        assert!(compact.route_leg(request.clone()).is_ok(), "{profile:?}");
        request.options.sar = Some(crate::RouteSarOptions {
            relaxations: crate::RouteSarRelaxations {
                vehicle_on_paths: Some(Default::default()),
                ..Default::default()
            },
        });
        assert_eq!(
            compact.route_leg(request).unwrap_err().error,
            crate::RouteError::SarUnavailable {
                relaxation: Kind::VehicleOnPaths
            },
            "{profile:?}"
        );
    }
    // A request without SAR, or with an empty SAR option, routes as before.
    let plain = route(
        &compact,
        points[0],
        points[1],
        MobilityProfile::Wheeled,
        |_| {},
    )
    .unwrap();
    let empty = route(
        &compact,
        points[0],
        points[1],
        MobilityProfile::Wheeled,
        |request| {
            request.options.sar = Some(crate::RouteSarOptions::default());
        },
    )
    .unwrap();
    assert_eq!(plain.edge_ids, empty.edge_ids);
    assert_eq!(plain.cost.to_bits(), empty.cost.to_bits());
    assert!(plain.sar.is_none());
    assert_eq!(empty.sar.as_ref().unwrap().uses, Vec::new());
}

/// SAR options parse from snake_case and camelCase alike, with the
/// defaults for every field left out.
#[test]
fn sar_options_parse_with_aliases_and_defaults() {
    let snake: crate::RouteOptions = serde_json::from_str(
        r#"{"sar": {"relaxations": {"turn_restrictions": {}, "off_network": {"max_leg_m": 900},
            "conditional": {}}}}"#,
    )
    .unwrap();
    let camel: crate::RouteOptions = serde_json::from_str(
        r#"{"sar": {"relaxations": {"turnRestrictions": {}, "offNetwork": {"maxLegM": 900},
            "conditional": {"ignore": true}}}}"#,
    )
    .unwrap();
    assert_eq!(snake, camel);
    let sar = snake.sar.unwrap();
    assert_eq!(sar.turn_restriction_penalty_s(), Some(60.0));
    assert_eq!(sar.off_network_max_leg_m(), Some(900.0));
    assert!(sar.ignores_conditional());
    let legal: crate::RouteSarOptions =
        serde_json::from_str(r#"{"relaxations": {"legal_access": {}, "wrong_way": {}}}"#).unwrap();
    let legal_access = legal.relaxations.legal_access.unwrap();
    assert_eq!(legal_access.factor, 1.2);
    assert!(!legal_access.values.iter().any(|value| value == "military"));
    assert_eq!(legal.relaxations.wrong_way.unwrap().entry_s, 30.0);
    let overrides: crate::RouteOptions = serde_json::from_str(
        r#"{"edgeSpeedOverrides": {"5": 30}, "openedEdgeIds": [7],
            "edgeSpeedOverrideRanges": [{"edgeId": 5, "startFraction": 0, "endFraction": 0.5, "speedKph": 20}]}"#,
    )
    .unwrap();
    assert_eq!(overrides.edge_speed_overrides[&5], 30.0);
    assert!(overrides.opened_edge_ids.contains(&7));
    assert_eq!(overrides.edge_speed_override_ranges[0].speed_kph, 20.0);
    // Options without the new fields serialize as before.
    let text = serde_json::to_string(&crate::RouteOptions::default()).unwrap();
    assert!(!text.contains("sar") && !text.contains("SpeedOverride") && !text.contains("opened"));
}
