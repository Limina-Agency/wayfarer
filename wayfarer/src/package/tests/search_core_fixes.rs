//! Search-core review fixes (2026-10-28): U-turns, loops back onto the origin
//! edge, approach costs, the exact stop, override bounds, budgets

use super::derived_columns::{ALL_TEST_PROFILES, costing_grid_graph, utc_ms};
use super::overlays::grid_overlay;
use super::*;
use wayfarer_package::turn_cost;

pub(super) fn small_graph(name: &str, ways: Vec<RoutableWay>) -> RoadGraph {
    let mut builder = RoadGraphBuilder::new(name);
    for way in ways {
        builder.push_way(way);
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

/// The package route equals the reference route: path and cost.
fn assert_route_parity(
    oracle: &ReferenceEngine<'_>,
    compact: &RoutingEngine,
    origin: GeoPoint,
    destination: GeoPoint,
    configure: impl Fn(&mut LegRequest),
) -> LegResult {
    let expected = route(
        oracle,
        origin,
        destination,
        MobilityProfile::Wheeled,
        &configure,
    )
    .expect("reference route");
    let actual = route(
        compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        &configure,
    )
    .expect("package route");
    assert_eq!(expected.edge_ids, actual.edge_ids);
    assert!(
        (expected.cost - actual.cost).abs() <= 1e-6 * expected.cost.max(1.0),
        "reference {} vs package {}",
        expected.cost,
        actual.cost
    );
    actual
}

/// A dead-end spur: a route that starts heading into it must turn back at
/// its end, which costs a U-turn; an isochrone reaches the spur's way out
/// the same way (the tile-backed expansion never reversed, so it missed it).
#[test]
fn u_turns_onto_the_opposing_edge_pay_the_u_turn_cost() {
    let dir = tempdir().unwrap();
    let both = DirectionalAccess::Both;
    let residential = RoadType::Residential;
    let graph = small_graph(
        "u-turn",
        vec![
            way(1, (0.0, 0.0), (0.0, 0.002), 10, 11, residential, both),
            way(2, (0.0, 0.002), (0.0, 0.004), 11, 12, residential, both),
        ],
    );
    let (into_spur, out_of_spur) = (
        edge_between(&graph, 2, 11, 12),
        edge_between(&graph, 2, 12, 11),
    );
    let reader = persist(&graph, &dir.path().join("u-turn.mrt"));
    let (oracle, compact) = engines(&reader);
    let (origin, destination) = (GeoPoint::new(0.0, 0.003), GeoPoint::new(0.0, 0.001));
    let eastbound = |request: &mut LegRequest| {
        request.origin_options.heading_deg = Some(90);
        request.origin_options.heading_tolerance_deg = Some(20);
    };
    let turned = assert_route_parity(&oracle, &compact, origin, destination, eastbound);
    assert_eq!(&turned.edge_ids[..2], &[into_spur, out_of_spur]);
    let direct = assert_route_parity(&oracle, &compact, origin, destination, |_| {});
    assert_eq!(direct.edge_ids[0], out_of_spur);
    let u_turn = crate::costing::U_TURN_COST_METRE_EQUIVALENTS
        * crate::costing::TURN_COST_SECONDS_PER_METRE_EQUIVALENT;
    // Turning back adds the spur's far half twice and the U-turn.
    assert!(
        turned.cost > direct.cost + u_turn,
        "{} vs {}",
        turned.cost,
        direct.cost
    );

    let request = crate::RouteIsochroneRequest::new(
        destination,
        MobilityProfile::Wheeled,
        vec![crate::RouteIsochroneContour {
            contour: 600.0,
            metric: crate::RouteIsochroneMetric::TimeSeconds,
        }],
    );
    let expected = oracle.isochrone(request.clone()).unwrap();
    let actual = compact.isochrone(request).unwrap();
    assert_isochrone_parity(&expected, &actual, "u-turn");
    assert!(actual.buckets[0].edge_ids.contains(&out_of_spur));
}

/// A one-way loop: a destination behind the origin on the origin's own
/// one-way edge is reached around the loop, onto the stretch the origin
/// seed did not cover (it used to be `NoPath`), by routes and matrices.
#[test]
fn a_destination_behind_the_origin_on_a_one_way_edge_is_reached_around_the_loop() {
    let dir = tempdir().unwrap();
    let both = DirectionalAccess::Both;
    let residential = RoadType::Residential;
    let graph = small_graph(
        "one-way-loop",
        vec![
            way(
                1,
                (0.0, 0.0),
                (0.0, 0.002),
                10,
                11,
                residential,
                DirectionalAccess::Forward,
            ),
            way(2, (0.0, 0.002), (0.002, 0.002), 11, 12, residential, both),
            way(3, (0.002, 0.002), (0.002, 0.0), 12, 13, residential, both),
            way(4, (0.002, 0.0), (0.0, 0.0), 13, 10, residential, both),
        ],
    );
    let one_way = edge_between(&graph, 1, 10, 11);
    let reader = persist(&graph, &dir.path().join("loop.mrt"));
    let (oracle, compact) = engines(&reader);
    let (origin, destination) = (GeoPoint::new(0.0, 0.0015), GeoPoint::new(0.0, 0.0005));
    for force in [false, true] {
        crate::package::search::patch::dijkstra::force(force);
        let route = assert_route_parity(&oracle, &compact, origin, destination, |_| {});
        assert_eq!(route.edge_ids.len(), 5, "{:?}", route.edge_ids);
        assert_eq!(route.edge_ids.first(), Some(&one_way));
        assert_eq!(route.edge_ids.last(), Some(&one_way));
        crate::package::search::patch::dijkstra::force(false);
        let mut request = crate::RouteMatrixRequest::new(
            vec![origin],
            vec![destination],
            MobilityProfile::Wheeled,
        );
        request.options.max_correlation_distance_m = 60;
        let cells = compact.matrix(request.clone());
        assert_matrix_parity(&oracle.matrix(request), &cells);
        assert_eq!(cells.cells[0].edge_ids, route.edge_ids);
    }
}

/// Snap distance enters the search as an approach cost: a candidate 45 m
/// away no longer wins with a direct same-edge path when the nearest
/// candidate's route costs less than that direct path plus the extra
/// approach. Routes, matrices and isochrones agree with the reference, and
/// reported costs leave the approach out.
#[test]
fn far_candidates_pay_their_approach() {
    let dir = tempdir().unwrap();
    let graph = junction_graph();
    let (j_n, n_ne) = (
        edge_between(&graph, 3, 11, 13),
        edge_between(&graph, 5, 13, 14),
    );
    let reader = persist(&graph, &dir.path().join("junction.mrt"));
    let (oracle, compact) = engines(&reader);
    let (origin, destination) = (GeoPoint::new(0.0016, 0.002), GeoPoint::new(0.002, 0.0031));
    let route = assert_route_parity(&oracle, &compact, origin, destination, |_| {});
    // Not the direct path from the junction node 45 m away along N -> NE.
    assert_eq!(route.edge_ids, vec![j_n, n_ne]);
    let records = |id: u64| {
        compact
            .route_graph_view()
            .search_edge_by_id(id)
            .expect("record")
    };
    let options = crate::RouteOptions::default();
    let policy = crate::costing::CostingPolicy::new(MobilityProfile::Wheeled, &options);
    let cost = |id: u64| match policy.edge_cost(&records(id)) {
        crate::costing::EdgeCostDecision::Allowed(costed) => costed.cost,
        _ => panic!("edge {id} is not accessible"),
    };
    let unpriced = cost(j_n) * 0.2
        + policy.transition_cost_for_records(&records(j_n), &records(n_ne))
        + cost(n_ne) * 0.55;
    assert!(
        (route.cost - unpriced).abs() <= 1e-3,
        "{} vs {unpriced}",
        route.cost
    );

    let mut request =
        crate::RouteMatrixRequest::new(vec![origin], vec![destination], MobilityProfile::Wheeled);
    request.options.max_correlation_distance_m = 60;
    let cells = compact.matrix(request.clone());
    assert_matrix_parity(&oracle.matrix(request), &cells);
    assert_eq!(cells.cells[0].edge_ids, route.edge_ids);

    let mut request = crate::RouteIsochroneRequest::new(
        origin,
        MobilityProfile::Wheeled,
        vec![crate::RouteIsochroneContour {
            contour: 40.0,
            metric: crate::RouteIsochroneMetric::TimeSeconds,
        }],
    );
    request.options.max_correlation_distance_m = 60;
    let expected = oracle.isochrone(request.clone()).unwrap();
    let actual = compact.isochrone(request).unwrap();
    assert_isochrone_parity(&expected, &actual, "approach");
}

/// Asserts that `bound` is consistent on every edge of `costs` (forward, or
/// `reversed`): it drops by at most the edge's cost and turn floor, which the
/// metrics count. Returns the edges checked.
pub(super) fn assert_consistent(
    g: &SearchGraph<'_>,
    costs: &[f64],
    reversed: bool,
    bound: impl Fn(u32) -> f64,
    context: &str,
) -> usize {
    let mut checked = 0;
    let floors = turn_cost::turn_floors(&**g);
    for (edge, cost) in costs.iter().enumerate() {
        if !cost.is_finite() {
            continue;
        }
        let cost = cost + f64::from(floors[edge]);
        let (mut from, mut to) = (g.edge_source(edge), g.edge_target[edge]);
        if reversed {
            std::mem::swap(&mut from, &mut to);
        }
        let (high, low) = (bound(from), bound(to));
        // An infinite bound proves the node useless.
        if high.is_finite() {
            assert!(
                high <= low + cost + 1e-6 * high.max(1.0),
                "{context} edge {edge} {reversed}: {high} > {low} + {cost}"
            );
            checked += 1;
        }
    }
    checked
}

/// Across every usable edge `u -> v` of a column, the CCH potential towards
/// a target set drops by at most the edge's cost and turn floor, and the
/// potential from it rises by at most that.
#[test]
fn cch_potentials_are_consistent() {
    let dir = tempdir().unwrap();
    let none = rustc_hash::FxHashMap::default();
    for (name, graph) in [("grid", grid_graph()), ("costing", costing_grid_graph())] {
        let reader = persist(&graph, &dir.path().join(format!("{name}.mrt")));
        let g = reader.package.view();
        let nodes = (0..g.node_count as u32).collect::<Vec<_>>();
        let mut checked = 0;
        for profile in ALL_TEST_PROFILES {
            let handle = reader
                .package
                .request_column(profile, &Default::default(), true);
            let column = handle.column(&g);
            let Some(plan) = search::potential_plan(g, &column, &none, false) else {
                continue;
            };
            let costs = (0..g.edge_count as u32)
                .map(|edge| f64::from(column.cost(edge)))
                .collect::<Vec<_>>();
            let scratch = <[std::cell::RefCell<cch::PotentialScratch>; 2]>::default();
            for (targets, reversed) in nodes
                .chunks(3)
                .flat_map(|targets| [(targets, false), (targets, true)])
            {
                let potential = plan.potential(targets, reversed, &[], &scratch[0], &scratch[1]);
                for target in targets {
                    assert_eq!(potential.get(*target), 0.0);
                }
                let context = format!("{name} {profile:?} {targets:?}");
                checked +=
                    assert_consistent(&g, &costs, reversed, |node| potential.get(node), &context);
            }
        }
        assert!(checked > 1_000, "{name}: {checked}");
    }
}

/// Gated CCH potentials (see `search::gates`) under random discounts and
/// opened edges stay consistent on every edge at its request cost, forward
/// and backward, and vanish at their targets.
#[test]
fn discount_gate_bounds_are_consistent() {
    use super::search::gates::DiscountGate;
    let dir = tempdir().unwrap();
    let graph = costing_grid_graph();
    let reader = persist(&graph, &dir.path().join("gates.mrt"));
    let g = reader.package.view();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let scratch = <[std::cell::RefCell<cch::PotentialScratch>; 2]>::default();
    let mut checked = 0;
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let handle = reader
            .package
            .request_column(profile, &Default::default(), true);
        let column = handle.column(&g);
        for round in 0..8 {
            // Discounts on a random share of the edges, and every edge the
            // column cannot use opened at a random cost per metre.
            let share = [0.02, 0.1, 0.3, 0.6][round % 4];
            let mut request_cost = (0..g.edge_count as u32)
                .map(|edge| f64::from(column.cost(edge)))
                .collect::<Vec<_>>();
            let mut gates = Vec::new();
            let mut overrides = rustc_hash::FxHashMap::default();
            for edge in 0..g.edge_count as u32 {
                let base = f64::from(column.cost(edge));
                let cost = if base.is_finite() {
                    if next() >= share {
                        continue;
                    }
                    base * (0.02 + 0.9 * next())
                } else if round % 2 == 1 {
                    f64::from(g.edge_length[edge as usize]) * (0.01 + 0.5 * next())
                } else {
                    continue;
                };
                // The bounds see the cost the search reads.
                let cost = f64::from(cost as f32);
                request_cost[edge as usize] = cost;
                overrides.insert(edge, cost as f32);
                gates.push(DiscountGate {
                    edge,
                    source: g.edge_source(edge as usize),
                    target: g.edge_target[edge as usize],
                    cost,
                    ratio: if base.is_finite() { cost / base } else { 0.0 },
                });
            }
            let plan = search::potential_plan(g, &column, &overrides, true).expect("gated plan");
            for reversed in [false, true] {
                // Targets at random offsets (an endpoint candidate's edge
                // rest and approach), some at 0.
                let targets = (0..3)
                    .map(|index| {
                        let node = (next() * g.node_count as f64) as u32;
                        let offset = if index == 0 { 0.0 } else { 200.0 * next() };
                        (node, offset)
                    })
                    .collect::<Vec<_>>();
                let potential = plan.potential_with_offsets(
                    &targets,
                    reversed,
                    &gates,
                    &scratch[0],
                    &scratch[1],
                );
                for (target, offset) in &targets {
                    assert!(potential.get(*target) <= *offset, "{target} at {offset}");
                }
                let context = format!("{profile:?} round {round}");
                checked += assert_consistent(
                    &g,
                    &request_cost,
                    reversed,
                    |node| potential.get(node),
                    &context,
                );
            }
        }
    }
    assert!(checked > 1_000, "{checked}");
}

/// Random discounts, fast speed overrides and opened edges, with and without
/// an overlay patch, under both bidirectional stops and forward only: routes
/// and matrices keep the reference's costs through the discount gates, and
/// the scaled fallback (past the gate limit) does too.
#[test]
fn discount_gates_keep_routes_exact() {
    use crate::package::search::patch::dijkstra;
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("gates.mrt"));
    let (oracle, compact) = engines(&reader);
    let edges = graph
        .graph
        .edge_references()
        .map(|edge| edge.weight().edge_id)
        .collect::<Vec<_>>();
    let footway = [
        grid_edge(&graph, (1, 3), (2, 3)),
        grid_edge(&graph, (2, 3), (1, 3)),
    ];
    let overlay = grid_overlay(&graph);
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let points = grid_points();
    let mut compared = 0;
    for round in 0..6 {
        let mut options = crate::RouteOptions::default();
        let share = [0.05, 0.2, 0.5][round % 3];
        for edge in &edges {
            if next() < share {
                if next() < 0.7 {
                    options
                        .edge_cost_multipliers
                        .insert(*edge, 0.05 + 0.9 * next());
                } else {
                    options
                        .edge_speed_overrides
                        .insert(*edge, 60.0 + 100.0 * next());
                }
            }
        }
        if round % 2 == 1 {
            options.opened_edge_ids.extend(footway);
            options.edge_cost_multipliers.insert(footway[0], 0.05);
        }
        for (overlaid, exact, forward, fallback) in [
            (false, false, false, false),
            (false, true, false, false),
            (false, false, true, false),
            (true, false, false, false),
            (true, true, false, false),
            (false, false, false, true),
            (true, false, false, true),
        ] {
            crate::debug::force_exact_stop(exact);
            dijkstra::force(forward);
            super::search::gates::force_gate_limit(fallback.then_some(0));
            for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
                let configure = |request: &mut LegRequest| {
                    request.options = crate::RouteOptions {
                        max_correlation_distance_m: request.options.max_correlation_distance_m,
                        ..options.clone()
                    };
                    if overlaid {
                        request.options.dynamic_overlay = Some(overlay.clone());
                    }
                };
                for origin in &points {
                    for destination in &points {
                        if origin == destination {
                            continue;
                        }
                        let expected = route(&oracle, *origin, *destination, profile, configure);
                        let actual = route(&compact, *origin, *destination, profile, configure);
                        let context = format!(
                            "round {round} overlay {overlaid} exact {exact} forward {forward} \
                             fallback {fallback} {profile:?} {origin:?} -> {destination:?}"
                        );
                        assert_eq!(expected.is_some(), actual.is_some(), "{context}");
                        if let (Some(expected), Some(actual)) = (expected, actual) {
                            assert!(
                                (expected.cost - actual.cost).abs()
                                    <= 1e-4 * expected.cost.max(1.0),
                                "{context}: reference {} vs package {}",
                                expected.cost,
                                actual.cost
                            );
                            compared += 1;
                        }
                    }
                }
                if !forward {
                    let mut request =
                        crate::RouteMatrixRequest::new(points.clone(), points.clone(), profile);
                    request.options = options.clone();
                    request.options.max_correlation_distance_m = 60;
                    if overlaid {
                        request.options.dynamic_overlay = Some(overlay.clone());
                    }
                    assert_matrix_parity(&oracle.matrix(request.clone()), &compact.matrix(request));
                }
            }
            dijkstra::force(false);
            crate::debug::force_exact_stop(false);
            super::search::gates::force_gate_limit(None);
        }
    }
    assert!(compared > 1_000, "{compared}");
}

/// The default stop (on consistent bounds) and the exact (symmetric) stop
/// agree with the reference on every grid route, plain and overlaid.
#[test]
fn routes_match_reference_with_either_stop() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let overlay = grid_overlay(&graph);
    for exact in [false, true] {
        crate::debug::force_exact_stop(exact);
        assert_routes_match_reference(&oracle, &compact, &overlay, exact);
    }
    crate::debug::force_exact_stop(false);
}

fn assert_routes_match_reference(
    oracle: &ReferenceEngine<'_>,
    compact: &RoutingEngine,
    overlay: &crate::RouteDynamicOverlay,
    exact: bool,
) {
    let mut compared = 0;
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in grid_points() {
            for destination in grid_points() {
                if origin == destination {
                    continue;
                }
                for overlaid in [false, true] {
                    let configure = |request: &mut LegRequest| {
                        if overlaid {
                            request.options.dynamic_overlay = Some(overlay.clone());
                        }
                    };
                    let expected = route(oracle, origin, destination, profile, configure);
                    let actual = route(compact, origin, destination, profile, configure);
                    let context = format!(
                        "exact stop {exact}: {profile:?} {origin:?} -> {destination:?} {overlaid}"
                    );
                    assert_eq!(expected.is_some(), actual.is_some(), "{context}");
                    if let (Some(expected), Some(actual)) = (expected, actual) {
                        assert!(
                            (expected.cost - actual.cost).abs() <= 1e-6 * expected.cost.max(1.0),
                            "{context}: reference {} vs package {}",
                            expected.cost,
                            actual.cost
                        );
                        compared += 1;
                    }
                }
            }
        }
    }
    assert!(compared > 100, "{compared}");
}

/// Overrides that lower costs become discount gates: the potentials keep
/// their scale and the straight-line factor drops to the least cost per
/// metre of the gates. Past the gate limit, the fallback scales the bounds by
/// the least ratio (not the product of all ratios), and so does the
/// potential plan.
#[test]
fn lowered_costs_become_gates_or_scale_the_bounds_by_the_least_ratio() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let package = &reader.package;
    let view = package.view();
    let handle = package.request_column(MobilityProfile::Wheeled, &Default::default(), true);
    let column = handle.column(&view);
    let lowered = [
        (resolve(&view, grid_edge(&graph, (2, 3), (2, 4))), 0.3),
        (resolve(&view, grid_edge(&graph, (3, 2), (3, 3))), 0.5),
    ];
    let overrides = lowered
        .iter()
        .map(|(edge, ratio)| (*edge, column.cost(*edge) * *ratio as f32))
        .collect::<rustc_hash::FxHashMap<_, _>>();
    let none = rustc_hash::FxHashMap::default();

    let gated = super::search::analysis::override_bounds(view, column, &overrides, &none);
    assert!(!gated.fell_back());
    let mut gate_edges = gated.gates.iter().map(|gate| gate.edge).collect::<Vec<_>>();
    gate_edges.sort_unstable();
    let mut expected = lowered.iter().map(|(edge, _)| *edge).collect::<Vec<_>>();
    expected.sort_unstable();
    assert_eq!(gate_edges, expected);
    for gate in &gated.gates {
        assert_eq!(gate.cost, f64::from(overrides[&gate.edge]));
    }
    assert!(gated.heuristic_cost_per_m <= column.heuristic_cost_per_m);
    assert!(gated.heuristic_cost_per_m >= column.heuristic_cost_per_m * 0.3 * (1.0 - 1e-6));
    let plain = search::potential_plan(view, &column, &none, false).expect("plan");
    let gated_plan = search::potential_plan(view, &column, &overrides, true).expect("plan");
    assert_eq!(gated_plan.factor, plain.factor);

    let bounds =
        super::search::analysis::override_bounds_with_limit(view, column, &overrides, &none, 1);
    assert!(bounds.fell_back() && bounds.gates.is_empty());
    let least = 0.3 * (1.0 - 1e-6);
    assert!(
        (bounds.heuristic_cost_per_m - column.heuristic_cost_per_m * least).abs()
            <= 1e-6 * column.heuristic_cost_per_m
    );
    let scaled = search::potential_plan(view, &column, &overrides, false).expect("plan");
    assert!((scaled.factor - plain.factor * least).abs() <= 1e-6 * plain.factor);
}

/// The destination-only edges a strict pass unblocks gate the strict column,
/// but the potentials' metric has them at their cost: they do not weaken the
/// bounds, so a matrix customizes no metric for them. A discount does.
#[test]
fn unblocked_pockets_are_not_below_the_potentials_metric() {
    use super::search::OverridesBelow;

    let dir = tempdir().unwrap();
    let graph = grid_with_private_ring();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let package = &reader.package;
    let view = package.view();
    let profile = MobilityProfile::Wheeled;
    let handle = package.request_column(profile, &Default::default(), false);
    let column = handle.column(&view);
    let pockets = package.destination_pockets(profile);
    let private =
        (0..view.edge_count as u32).filter(|edge| pockets.pocket_of(&view, *edge).is_some());
    let mut overrides = rustc_hash::FxHashMap::default();
    let unblocked = package.unblock_destination_pockets(
        &Default::default(),
        profile,
        private,
        &mut overrides,
        &mut Default::default(),
    );
    assert!(!unblocked.is_empty());
    let none = rustc_hash::FxHashMap::default();
    let bounds = super::search::analysis::override_bounds(view, column, &overrides, &none);
    assert!(!bounds.gates.is_empty());
    assert_eq!(
        OverridesBelow::of_column(view, &column, &overrides),
        Some(None)
    );

    let plain = (0..view.edge_count as u32)
        .find(|edge| !unblocked.contains_key(edge) && column.cost(*edge).is_finite())
        .expect("a public edge");
    overrides.insert(plain, column.cost(plain) * 0.5);
    let below = OverridesBelow::of_column(view, &column, &overrides).expect("potentials");
    assert!(below.is_some());
    // Compared ahead or by the plan itself, the bounds are the same.
    for has_gates in [true, false] {
        let own = search::potential_plan(view, &column, &overrides, has_gates).expect("plan");
        let ahead = search::potential_plan_below(view, &column, below, has_gates).expect("plan");
        assert_eq!(own.factor, ahead.factor);
    }
}

fn resolve(view: &SearchGraph<'_>, edge_id: u64) -> u32 {
    super::search::analysis::resolve_edge_id(*view, edge_id).expect("compact edge")
}

/// A candidate limit beyond what the searches track is clamped.
#[test]
fn candidate_limit_is_clamped() {
    let options = crate::RouteOptions {
        candidate_limit: 300,
        ..Default::default()
    };
    assert_eq!(crate::CorrelationPolicy::from(&options).candidate_limit, 16);
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let (origin, destination) = (grid_points()[0], grid_points()[3]);
    assert_route_parity(&oracle, &compact, origin, destination, |request| {
        request.options.candidate_limit = 300;
        request.options.max_correlation_distance_m = 400;
    });
}

/// One-to-many rows break equal-cost ties like routes, so a row's cell has
/// the route's path.
#[test]
fn matrix_rows_take_the_routes_paths() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let sources = &grid_points()[..3];
    let targets = many_grid_targets();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let mut request =
            crate::RouteMatrixRequest::new(sources.to_vec(), targets.clone(), profile);
        request.options.max_correlation_distance_m = 60;
        for cell in compact.matrix(request).cells {
            let (origin, destination) = (sources[cell.source_index], targets[cell.target_index]);
            let Some(route) = route(&compact, origin, destination, profile, |_| {}) else {
                assert!(cell.cost.is_none());
                continue;
            };
            assert_eq!(
                cell.edge_ids, route.edge_ids,
                "{profile:?} {origin:?} -> {destination:?}"
            );
        }
    }
}

/// A route search that runs out of budget after finding a route returns it,
/// flagged, with a gap that bounds how much dearer than optimal it is.
#[test]
fn routes_out_of_budget_keep_their_best_route() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let (mut flagged, mut failed) = (0, 0);
    for origin in grid_points() {
        for destination in grid_points() {
            let profile = MobilityProfile::Wheeled;
            if origin == destination {
                continue;
            }
            let Some(exact) = route(&compact, origin, destination, profile, |_| {}) else {
                continue;
            };
            let visited = exact.diagnostics.visited_edge_count;
            for budget in [visited / 2, visited.saturating_sub(1)] {
                let mut request = LegRequest::new(origin, destination, profile);
                request.options.max_correlation_distance_m = 60;
                request.options.max_visited_edge_count = Some(budget);
                match compact.route_leg(request) {
                    // The budget counts the search's own visits (not the
                    // direct-pair checks), so a route may still be proven.
                    Ok(bounded) if !bounded.diagnostics.search_budget_exceeded => {
                        assert_eq!(bounded.edge_ids, exact.edge_ids);
                    }
                    Ok(bounded) => {
                        let gap = bounded.diagnostics.search_optimality_gap_millicost.unwrap();
                        // Reported costs leave approach costs out, so compare
                        // routes between the same end edges.
                        if bounded.edge_ids.first() == exact.edge_ids.first()
                            && bounded.edge_ids.last() == exact.edge_ids.last()
                        {
                            assert!(bounded.cost >= exact.cost - 1e-6);
                            assert!(bounded.cost - exact.cost <= gap as f64 / 1e3 + 1e-6);
                        }
                        flagged += 1;
                    }
                    Err(error) => {
                        assert!(error.error.is_search_budget_exceeded(), "{error:?}");
                        failed += 1;
                    }
                }
            }
        }
    }
    assert!(
        flagged > 0 && failed > 0,
        "{flagged} flagged, {failed} failed"
    );
}

/// A desktop package pools a search state per matrix thread.
#[test]
fn desktop_pools_a_state_per_matrix_thread() {
    assert!(
        RoutePackageMemoryProfile::Desktop.pooled_search_states() >= rayon::current_num_threads()
    );
    assert_eq!(
        RoutePackageMemoryProfile::Mobile.pooled_search_states(),
        RoutePackageMemoryProfile::Mobile.matrix_threads().unwrap()
    );
}

/// Conditional tags are sparse overrides: requests at different evaluation
/// times share one column (the stored one for otherwise default options).
#[test]
fn conditional_evaluation_times_share_one_column() {
    let dir = tempdir().unwrap();
    let reader = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let package = &reader.package;
    assert!(!package.view().conditional_edges.is_empty());
    let at = |hour, avoid_motorways| crate::RouteCostingOptions {
        avoid_motorways,
        conditional_restriction_eval_at_ms: Some(utc_ms(3, hour)),
        ..Default::default()
    };
    let derived = |options: &crate::RouteCostingOptions| match package.request_column(
        MobilityProfile::Wheeled,
        options,
        true,
    ) {
        columns::ColumnHandle::Derived(column) => Some(column),
        columns::ColumnHandle::Stored { .. } => None,
    };
    assert!(derived(&at(8, 0.0)).is_none());
    let (morning, night) = (
        derived(&at(8, 0.5)).unwrap(),
        derived(&at(23, 0.5)).unwrap(),
    );
    assert!(Arc::ptr_eq(&morning, &night));
}

/// Two ways around a block after a shared stretch: the alternative is
/// judged and reported by its cost under the request's own options (without
/// the search's penalty on the shared, penalised stretch), which is the cost
/// of routing it with the primary's own branch blocked, and its shared share
/// is by length.
#[test]
fn alternatives_report_their_own_cost() {
    let dir = tempdir().unwrap();
    let both = DirectionalAccess::Both;
    let residential = RoadType::Residential;
    let graph = small_graph(
        "diamond",
        vec![
            way(1, (0.0, -0.001), (0.0, 0.0), 10, 11, residential, both),
            way(2, (0.0, 0.0), (0.0, 0.0005), 11, 16, residential, both),
            way(3, (0.0, 0.0005), (0.001, 0.0015), 16, 12, residential, both),
            way(4, (0.001, 0.0015), (0.0, 0.0025), 12, 13, residential, both),
            way(
                5,
                (0.0, 0.0005),
                (-0.0012, 0.0015),
                16,
                14,
                residential,
                both,
            ),
            way(
                6,
                (-0.0012, 0.0015),
                (0.0, 0.0025),
                14,
                13,
                residential,
                both,
            ),
            way(7, (0.0, 0.0025), (0.0, 0.0035), 13, 15, residential, both),
        ],
    );
    let (shared, branch) = (
        edge_between(&graph, 2, 11, 16),
        [
            edge_between(&graph, 3, 16, 12),
            edge_between(&graph, 4, 12, 13),
        ],
    );
    let reader = persist(&graph, &dir.path().join("diamond.mrt"));
    let (oracle, compact) = engines(&reader);
    let (origin, destination) = (GeoPoint::new(0.0, -0.0005), GeoPoint::new(0.0, 0.003));
    // Candidates on the approach ways only, none at the junctions.
    let near = |request: &mut LegRequest| request.options.max_correlation_distance_m = 20;
    let primary = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        |request| {
            near(request);
            request.options.alternatives.requested_alternative_count = 1;
        },
    )
    .unwrap();
    assert_eq!(&primary.edge_ids[1..4], &[shared, branch[0], branch[1]]);
    let [alternative] = &primary.alternatives[..] else {
        panic!("{:?}", primary.diagnostics);
    };
    // The alternative runs over the penalised shared stretch too.
    assert_eq!(alternative.edge_ids[1], shared);
    let detour = assert_route_parity(&oracle, &compact, origin, destination, |request| {
        near(request);
        request.options.blocked_edge_ids.extend(branch);
    });
    assert_eq!(alternative.edge_ids, detour.edge_ids);
    assert!(
        (alternative.cost - detour.cost).abs() <= 1e-6 * detour.cost,
        "alternative {} vs detour {}",
        alternative.cost,
        detour.cost
    );
    assert!((alternative.duration_s - detour.duration_s).abs() <= 1e-6 * detour.duration_s);
    // Half of each approach way and the shared stretch: about a third of the
    // length (three of five edges by count).
    assert!(
        (0.2..0.45).contains(&alternative.shared_edge_ratio),
        "{}",
        alternative.shared_edge_ratio
    );
}

/// Deterministic standard normal draws (xorshift64* and Box-Muller).
struct Gaussian(u64);

impl Gaussian {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    fn sample(&mut self) -> f64 {
        let (u, v) = (self.uniform(), self.uniform());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
}

/// The point `distance_m` along `points`.
fn point_along(points: &[GeoPoint], distance_m: f64) -> GeoPoint {
    let mut covered = 0.0;
    for segment in points.windows(2) {
        let length = segment[0].distance_to(segment[1]);
        if length > 0.0 && covered + length >= distance_m {
            let t = (distance_m - covered) / length;
            return GeoPoint::new(
                segment[0].lat + (segment[1].lat - segment[0].lat) * t,
                segment[0].lng + (segment[1].lng - segment[0].lng) * t,
            );
        }
        covered += length;
    }
    *points.last().unwrap()
}

#[test]
fn map_matching_attributes_match_the_route_legs_edges() {
    // A clean 1 Hz trace along a grid route: the match's edge attributes are
    // the route leg's, the first and last clipped to the matched positions.
    let graph = grid_graph();
    let engine = crate::test_support::engine(&graph);
    let points = grid_points();
    let route = route(
        &engine,
        points[0],
        points[1],
        MobilityProfile::Wheeled,
        |_| {},
    )
    .unwrap();
    let geometry_m = route
        .geometry
        .windows(2)
        .map(|segment| segment[0].distance_to(segment[1]))
        .sum::<f64>();
    // Every 8 m, and at the destination.
    let steps = (geometry_m / 8.0).ceil() as i32;
    let samples = (0..=steps)
        .map(|at| (f64::from(at) * 8.0).min(geometry_m))
        .enumerate()
        .map(|(at, along)| crate::NavigationPositionSample {
            position: point_along(&route.geometry, along),
            heading_degrees: None,
            speed_meters_per_second: None,
            sampled_at_ms: Some(at as i64 * 1000),
            accuracy_meters: None,
            provider: None,
        })
        .collect::<Vec<_>>();

    let result = crate::map_matching::match_navigation_trace(
        engine.route_graph_view(),
        &samples,
        MobilityProfile::Wheeled,
        crate::MapMatchOptions {
            attributes: true,
            ..crate::MapMatchOptions::default()
        },
    )
    .unwrap();

    assert_eq!(result.matched_edge_ids, route.edge_ids);
    let matched = &result.sub_paths[0].edges;
    let routed = &route.legs[0].edges;
    assert_eq!(matched.len(), routed.len());
    let last = routed.len() - 1;
    assert_eq!(matched[1..last], routed[1..last]);
    for at in [0, last] {
        assert_eq!(matched[at].edge_id, routed[at].edge_id);
        assert!((matched[at].distance_m - routed[at].distance_m).abs() < 1.0);
    }
    let last_sample = result.samples.len() - 1;
    for sample in &result.samples[1..last_sample] {
        let speed = sample.observed_speed_mps.unwrap();
        assert!((speed - 8.0).abs() < 0.5, "observed {speed} m/s");
    }
}

#[test]
fn map_matching_recovers_a_noisy_route_on_the_grid() {
    const SEEDS: u64 = 20;
    let graph = grid_graph();
    let engine = crate::test_support::engine(&graph);
    let points = grid_points();
    let route = route(
        &engine,
        points[0],
        points[1],
        MobilityProfile::Wheeled,
        |_| {},
    )
    .unwrap();
    assert!(route.edge_ids.len() >= 6, "{:?}", route.edge_ids);

    // The route's stretch of each edge (partial at either end), to know the
    // true edge of every sample.
    let view = engine.route_graph_view();
    let last = route.edge_ids.len() - 1;
    let stretches = route
        .edge_ids
        .iter()
        .enumerate()
        .map(|(at, edge_id)| {
            let length = f64::from(view.edge_by_id(*edge_id).unwrap().edge.distance_m);
            let from = if at == 0 {
                route.origin.fraction_along_edge
            } else {
                0.0
            };
            let to = if at == last {
                route.destination.fraction_along_edge
            } else {
                1.0
            };
            length * (to - from)
        })
        .collect::<Vec<_>>();
    let geometry_m = route
        .geometry
        .windows(2)
        .map(|segment| segment[0].distance_to(segment[1]))
        .sum::<f64>();
    let scale = stretches.iter().sum::<f64>() / geometry_m;

    // 1 Hz at 8 m/s with 5 m Gaussian noise; every 25th sample is an
    // outlier 40 m north and 40 m east of the road. Several noise seeds.
    let (mut scored, mut on_true_edge, mut genuine_rejected, mut sample_count) = (0, 0, 0, 0);
    for seed in 1..=SEEDS {
        let mut noise = Gaussian(0x9E37_79B9_7F4A_7C15 ^ seed);
        let (mut samples, mut truth) = (Vec::new(), Vec::new());
        let mut along = 0.0;
        while along <= geometry_m {
            let point = point_along(&route.geometry, along);
            let outlier = samples.len() % 25 == 12;
            let (north, east) = if outlier {
                (40.0, 40.0)
            } else {
                (5.0 * noise.sample(), 5.0 * noise.sample())
            };
            samples.push(crate::NavigationPositionSample {
                position: GeoPoint::new(
                    point.lat + north / 111_320.0,
                    point.lng + east / (111_320.0 * point.lat.to_radians().cos()),
                ),
                heading_degrees: None,
                speed_meters_per_second: None,
                sampled_at_ms: Some(samples.len() as i64 * 1000),
                accuracy_meters: None,
                provider: None,
            });
            let mut on = along * scale;
            let edge = stretches
                .iter()
                .position(|stretch| {
                    let inside = on <= *stretch;
                    on -= stretch;
                    inside
                })
                .unwrap_or(last);
            truth.push((!outlier).then_some(route.edge_ids[edge]));
            along += 8.0;
        }

        let result = crate::map_matching::match_navigation_trace(
            view,
            &samples,
            MobilityProfile::Wheeled,
            crate::MapMatchOptions::default(),
        )
        .unwrap();

        assert_eq!(result.sub_paths.len(), 1, "seed {seed}");
        assert_eq!(result.matched_edge_ids, route.edge_ids, "seed {seed}");
        let outliers = truth.iter().filter(|edge| edge.is_none()).count();
        let outliers_rejected = result
            .rejected_samples
            .iter()
            .filter(|sample| truth[sample.sample_index].is_none())
            .count();
        assert_eq!(outliers_rejected, outliers, "seed {seed}");
        genuine_rejected += result.rejected_sample_count - outliers_rejected;
        scored += samples.len() - outliers;
        on_true_edge += result
            .samples
            .iter()
            .filter(|sample| truth[sample.sample_index] == Some(sample.matched_edge_id))
            .count();
        sample_count += samples.len();
    }
    eprintln!(
        "grid traces: {SEEDS} seeds, {sample_count} samples, {on_true_edge}/{scored} genuine \
         samples on the true edge, {genuine_rejected} genuine samples rejected as outliers, \
         every path recovered and every outlier rejected"
    );
    assert!(
        on_true_edge as f64 >= 0.95 * scored as f64,
        "{on_true_edge}/{scored} samples on the true edge"
    );
}
