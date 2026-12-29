//! Dynamic overlays (patch graph)

use super::derived_columns::costing_grid_graph;
use super::*;

/// A connector between two points on edges.
pub(super) fn edge_connector(
    id: u64,
    kind: crate::RouteDynamicVirtualEdgeKind,
    source: (u64, f64),
    target: (u64, f64),
    cost: f64,
) -> crate::RouteDynamicVirtualEdge {
    crate::RouteDynamicVirtualEdge {
        edge_id: (1 << 63) | id,
        connector_id: format!("connector-{id}"),
        connector_type: kind,
        source_endpoint: None,
        source_point: None,
        source_edge_id: Some(source.0),
        source_fraction: Some(source.1),
        target_endpoint: None,
        target_point: None,
        target_edge_id: Some(target.0),
        target_fraction: Some(target.1),
        source_chunk_ids: Vec::new(),
        geometry: Vec::new(),
        distance_m: 10.0,
        cost,
        provenance: "test".into(),
    }
}

/// Patch arcs that no shortest path should use (connectors far costlier
/// than any route) must leave every route exactly as the static search
/// finds it: same cost, same edges. This checks the patch search's handling
/// of real edges, turn costs and both restriction kinds against the static
/// bidirectional search as an exact oracle.
#[test]
fn irrelevant_overlay_patch_leaves_routes_unchanged() {
    let dir = tempdir().unwrap();
    // Junction graph with a simple and a complex restriction.
    let mut junction = junction_graph();
    let w_j = edge_between(&junction, 1, 10, 11);
    let j_n = edge_between(&junction, 3, 11, 13);
    let j_e = edge_between(&junction, 2, 11, 12);
    let e_ne = edge_between(&junction, 4, 12, 14);
    junction.set_resolved_restrictions(vec![
        ResolvedEdgeRestriction::Simple {
            relation_id: 77,
            restriction: "no_left_turn".into(),
            from_edge_id: w_j,
            to_edge_id: j_n,
            via_node_id: 11,
            osm_mode_mask: OsmMode::MOTOR_VEHICLE,
            mobility_mode_mask: MobilityMode::WHEELED,
        },
        ResolvedEdgeRestriction::Complex {
            relation_id: 78,
            restriction: "no_straight_on".into(),
            from_edge_id: w_j,
            to_edge_id: e_ne,
            via_edge_ids: vec![j_e],
            osm_mode_mask: OsmMode::MOTOR_VEHICLE,
            mobility_mode_mask: MobilityMode::WHEELED,
        },
    ]);
    let grid = grid_graph();
    let cases = [
        (
            "grid",
            grid.clone(),
            grid_points(),
            vec![
                (grid_edge(&grid, (1, 1), (1, 2)), 0.5),
                (grid_edge(&grid, (3, 3), (3, 4)), 0.3),
                (grid_edge(&grid, (2, 2), (2, 3)), 0.6),
            ],
        ),
        (
            "junction",
            junction.clone(),
            vec![
                GeoPoint::new(0.0, 0.0004),
                GeoPoint::new(0.0016, 0.002),
                GeoPoint::new(0.002, 0.0031),
                GeoPoint::new(0.0, 0.0037),
            ],
            vec![(w_j, 0.5), (e_ne, 0.4), (j_n, 0.7)],
        ),
    ];
    for (name, graph, points, attachments) in cases {
        let reader = persist(&graph, &dir.path().join(format!("{name}.mrt")));
        let (_, compact) = engines(&reader);
        let mut overlay = crate::RouteDynamicOverlay::default();
        for (index, pair) in attachments.windows(2).enumerate() {
            overlay.virtual_edges.push(edge_connector(
                index as u64,
                crate::RouteDynamicVirtualEdgeKind::RoadToRoadBypass,
                pair[0],
                pair[1],
                1e7,
            ));
        }
        overlay.refresh_diagnostics();
        let mut compared = 0;
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            for origin in &points {
                for destination in &points {
                    if origin == destination {
                        continue;
                    }
                    let context = format!("{name} {profile:?} {origin:?} -> {destination:?}");
                    let plain = route(&compact, *origin, *destination, profile, |_| {});
                    let patched = route(&compact, *origin, *destination, profile, |request| {
                        request.options.dynamic_overlay = Some(overlay.clone());
                    });
                    assert_eq!(plain.is_some(), patched.is_some(), "{context}");
                    let (Some(plain), Some(patched)) = (plain, patched) else {
                        continue;
                    };
                    assert!(
                        (plain.cost - patched.cost).abs() <= 1e-6 * plain.cost.max(1.0),
                        "{context}: static {} vs patched {}",
                        plain.cost,
                        patched.cost
                    );
                    assert!(
                        (plain.duration_s - patched.duration_s).abs()
                            <= 1e-6 * plain.duration_s.max(1.0),
                        "{context}"
                    );
                    compared += 1;
                }
            }
        }
        assert!(compared > 10, "{name}: {compared}");
    }
}

#[allow(deprecated)]
/// A partly blocked origin edge: the route leaves on the usable fragment,
/// which pays the partial-block multiplier and still counts as traversing
/// the edge for a complex restriction (which the former tile-backed overlay
/// search ignored).
#[test]
fn overlay_fragments_keep_complex_restrictions() {
    let dir = tempdir().unwrap();
    let mut graph = junction_graph();
    let w_j = edge_between(&graph, 1, 10, 11);
    let j_e = edge_between(&graph, 2, 11, 12);
    let e_ne = edge_between(&graph, 4, 12, 14);
    graph.set_resolved_restrictions(vec![ResolvedEdgeRestriction::Complex {
        relation_id: 78,
        restriction: "no_straight_on".into(),
        from_edge_id: w_j,
        to_edge_id: e_ne,
        via_edge_ids: vec![j_e],
        osm_mode_mask: OsmMode::MOTOR_VEHICLE,
        mobility_mode_mask: MobilityMode::WHEELED,
    }]);
    let reader = persist(&graph, &dir.path().join("junction.mrt"));
    let (_, compact) = engines(&reader);
    let origin = GeoPoint::new(0.0, 0.001);
    let destination = GeoPoint::new(0.0008, 0.004);
    let overlay = crate::RouteDynamicOverlay::from_blocked_ranges(&[crate::RouteEdgeRange {
        edge_id: w_j,
        start_fraction: 0.1,
        end_fraction: 0.2,
    }]);
    let profile = MobilityProfile::Wheeled;
    // Unrestricted, the route runs straight through the restricted sequence.
    let free = persist(&junction_graph(), &dir.path().join("free.mrt"));
    let (_, free) = engines(&free);
    let unrestricted = route(&free, origin, destination, profile, |request| {
        request.options.dynamic_overlay = Some(overlay.clone());
    })
    .expect("unrestricted route");
    assert!(
        unrestricted
            .edge_ids
            .windows(3)
            .any(|window| window == [w_j, j_e, e_ne]),
        "{:?}",
        unrestricted.edge_ids
    );
    let plain = route(&compact, origin, destination, profile, |_| {}).expect("plain route");
    let patched = route(&compact, origin, destination, profile, |request| {
        request.options.dynamic_overlay = Some(overlay.clone());
    })
    .expect("patched route");
    assert_eq!(plain.edge_ids, patched.edge_ids);
    assert!(
        !patched
            .edge_ids
            .windows(3)
            .any(|window| window == [w_j, j_e, e_ne]),
        "{:?}",
        patched.edge_ids
    );
    // Same path; only the origin fragment's multiplier differs.
    let fragment = &patched.legs[0].edges[0];
    assert_eq!(fragment.edge_id, w_j);
    assert!(
        patched.legs[0].shape_segments[0]
            .quality_flags
            .contains(&crate::RouteShapeQualityFlag::SsvgPartialEdgeSplit)
    );
    let plain_first = plain.legs[0].edges[0].cost_breakdown.total_cost;
    assert!(
        (patched.cost - plain.cost - (fragment.cost_breakdown.total_cost - plain_first)).abs()
            <= 1e-4 * patched.cost,
        "{} vs {} ({} vs {})",
        patched.cost,
        plain.cost,
        fragment.cost_breakdown.total_cost,
        plain_first
    );
    assert!(patched.cost > plain.cost);
}

/// Fully blocked splits are infinite overrides: the same route as blocking
/// the edges by id.
#[test]
fn fully_blocked_overlay_splits_match_blocked_edges() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let blocked = [
        grid_edge(&graph, (2, 1), (2, 2)),
        grid_edge(&graph, (2, 2), (2, 1)),
        grid_edge(&graph, (1, 2), (2, 2)),
    ];
    let overlay = crate::RouteDynamicOverlay::from_blocked_ranges(
        &blocked
            .iter()
            .map(|edge_id| crate::RouteEdgeRange {
                edge_id: *edge_id,
                start_fraction: 0.0,
                end_fraction: 1.0,
            })
            .collect::<Vec<_>>(),
    );
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in grid_points() {
            for destination in grid_points() {
                if origin == destination {
                    continue;
                }
                let by_id = route(&compact, origin, destination, profile, |request| {
                    request.options.blocked_edge_ids.extend(blocked);
                });
                let by_overlay = route(&compact, origin, destination, profile, |request| {
                    request.options.dynamic_overlay = Some(overlay.clone());
                });
                assert_eq!(
                    by_id
                        .as_ref()
                        .map(|route| (route.cost, route.edge_ids.clone())),
                    by_overlay
                        .as_ref()
                        .map(|route| (route.cost, route.edge_ids.clone())),
                    "{profile:?} {origin:?} -> {destination:?}"
                );
            }
        }
    }
}

#[allow(deprecated)]
/// Partial blocks with bypass connectors around them and a long road-to-road
/// connector: every package overlay route is the reference overlay route
/// (same cost and duration; the same path except on exact ties), and its
/// steps reproduce its edge ids, connectors and flags.
#[test]
fn package_overlay_routes_match_reference_overlay_routes() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let splits = [
        (grid_edge(&graph, (1, 1), (1, 2)), 0.3, 0.6),
        (grid_edge(&graph, (1, 2), (1, 1)), 0.4, 0.7),
        (grid_edge(&graph, (2, 3), (3, 3)), 0.0, 0.5),
        (grid_edge(&graph, (3, 2), (3, 3)), 0.45, 1.0),
    ];
    let mut overlay = crate::RouteDynamicOverlay::from_blocked_ranges(
        &splits
            .iter()
            .map(|(edge_id, start, end)| crate::RouteEdgeRange {
                edge_id: *edge_id,
                start_fraction: *start,
                end_fraction: *end,
            })
            .collect::<Vec<_>>(),
    );
    for (index, (edge_id, start, end)) in splits.iter().enumerate() {
        if *start > 0.0 && *end < 1.0 {
            overlay.virtual_edges.push(edge_connector(
                index as u64,
                crate::RouteDynamicVirtualEdgeKind::RoadToRoadBypass,
                (*edge_id, *start),
                (*edge_id, *end),
                12.0,
            ));
        }
    }
    overlay.virtual_edges.push(edge_connector(
        10,
        crate::RouteDynamicVirtualEdgeKind::CrossCountry,
        (grid_edge(&graph, (0, 2), (0, 3)), 0.5),
        (grid_edge(&graph, (4, 1), (4, 2)), 0.5),
        25.0,
    ));
    overlay.refresh_diagnostics();
    let (mut compared, mut same_path, mut via_connector) = (0, 0, 0);
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in grid_points() {
            for destination in grid_points() {
                if origin == destination {
                    continue;
                }
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                let configure = |request: &mut LegRequest| {
                    request.options.dynamic_overlay = Some(overlay.clone());
                };
                let reference = route(&oracle, origin, destination, profile, configure);
                let patched = route(&compact, origin, destination, profile, configure);
                assert_eq!(reference.is_some(), patched.is_some(), "{context}");
                let (Some(reference), Some(patched)) = (reference, patched) else {
                    continue;
                };
                assert!(
                    (patched.cost - reference.cost).abs() <= 1e-4 * reference.cost.max(1.0),
                    "{context}: reference {} vs compact {}",
                    reference.cost,
                    patched.cost
                );
                assert!(
                    (patched.duration_s - reference.duration_s).abs()
                        <= 1e-4 * reference.duration_s.max(1.0),
                    "{context}: reference {}s vs compact {}s",
                    reference.duration_s,
                    patched.duration_s
                );
                compared += 1;
                same_path += usize::from(patched.edge_ids == reference.edge_ids);
                via_connector += usize::from(patched.edge_ids.iter().any(|id| id >> 63 == 1));
                // Steps reproduce the route: edge ids, connectors and flags.
                let segments = patched
                    .legs
                    .iter()
                    .flat_map(|leg| leg.shape_segments.iter())
                    .collect::<Vec<_>>();
                assert_eq!(segments.len(), patched.edge_ids.len(), "{context}");
                for segment in segments {
                    let connector = segment
                        .quality_flags
                        .contains(&crate::RouteShapeQualityFlag::SsvgConnector);
                    assert_eq!(connector, segment.edge_id >> 63 == 1, "{context}");
                }
            }
        }
    }
    assert!(compared > 40, "{compared}");
    assert!(via_connector > 0, "{via_connector}");
    eprintln!("overlay parity: {compared} compared, {same_path} on the same path");
}

#[allow(deprecated)]
/// Off-road endpoints joined to one road by endpoint connectors: the route
/// is the two connectors plus the road between their attachment points.
#[test]
fn package_overlay_connects_offroad_endpoints() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let edge = grid_edge(&graph, (0, 1), (0, 2));
    let along = |fraction: f64| GeoPoint::new(0.0, 0.0017 + (0.0029 - 0.0017) * fraction);
    let origin = GeoPoint::new(0.0002, along(0.2).lng);
    let destination = GeoPoint::new(0.0002, along(0.8).lng);
    let mut overlay = crate::RouteDynamicOverlay::default();
    let mut origin_connector = edge_connector(
        1,
        crate::RouteDynamicVirtualEdgeKind::Endpoint,
        (edge, 0.0),
        (edge, 0.2),
        20.0,
    );
    origin_connector.source_edge_id = None;
    origin_connector.source_fraction = None;
    origin_connector.source_endpoint = Some(crate::RouteDynamicEndpointKind::Origin);
    origin_connector.source_point = Some(origin);
    let mut destination_connector = edge_connector(
        2,
        crate::RouteDynamicVirtualEdgeKind::Endpoint,
        (edge, 0.8),
        (edge, 1.0),
        20.0,
    );
    destination_connector.target_edge_id = None;
    destination_connector.target_fraction = None;
    destination_connector.target_endpoint = Some(crate::RouteDynamicEndpointKind::Destination);
    destination_connector.target_point = Some(destination);
    overlay.virtual_edges = vec![origin_connector, destination_connector];
    overlay.refresh_diagnostics();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        // The road stretch alone, as a same-edge route.
        let stretch = route(&compact, along(0.2), along(0.8), profile, |_| {}).unwrap();
        assert_eq!(stretch.edge_ids, vec![edge], "{profile:?}");
        let patched = route(&compact, origin, destination, profile, |request| {
            request.options.dynamic_overlay = Some(overlay.clone());
        })
        .unwrap();
        assert_eq!(
            patched.edge_ids,
            vec![
                overlay.virtual_edges[0].edge_id,
                edge,
                overlay.virtual_edges[1].edge_id
            ],
            "{profile:?}"
        );
        assert!(
            (patched.cost - (40.0 + stretch.cost)).abs() <= 1e-6 * patched.cost,
            "{profile:?}: {} vs 40 + {}",
            patched.cost,
            stretch.cost
        );
        assert_eq!(patched.origin.snapped_point, origin);
        assert_eq!(patched.destination.snapped_point, destination);
        assert_eq!(patched.diagnostics.ssvg_endpoint_connector_used_count, 2);
        assert!(
            patched.legs[0].shape_segments[1]
                .quality_flags
                .contains(&crate::RouteShapeQualityFlag::SsvgPartialEdgeSplit)
        );
    }
}

/// Random overlays (partial and full blocks, edge-to-edge connectors and
/// endpoint connectors with random costs): the goal-directed patch search
/// (straight-line and connector-aware potential bounds) finds exactly the
/// costs plain Dijkstra over the same patch finds.
#[test]
fn overlay_patch_bounds_are_admissible() {
    use crate::package::search::patch::dijkstra;
    let dir = tempdir().unwrap();
    let graph = costing_grid_graph();
    let reader = persist(&graph, &dir.path().join("costing.mrt"));
    let (_, compact) = engines(&reader);
    let edges = graph
        .graph
        .edge_references()
        .map(|edge| edge.weight().edge_id)
        .collect::<Vec<_>>();
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let points = grid_points();
    let (mut compared, mut used_connector) = (0, 0);
    for round in 0..12 {
        let pick = |r: f64| edges[(r * edges.len() as f64) as usize % edges.len()];
        let ranges = (0..1 + round % 4)
            .map(|_| {
                let start = next() * 0.8;
                crate::RouteEdgeRange {
                    edge_id: pick(next()),
                    start_fraction: if next() < 0.2 { 0.0 } else { start },
                    end_fraction: if next() < 0.2 {
                        1.0
                    } else {
                        start + 0.05 + next() * 0.15
                    },
                }
            })
            .collect::<Vec<_>>();
        let mut overlay = crate::RouteDynamicOverlay::from_blocked_ranges(&ranges);
        for index in 0..1 + round % 3 {
            let (source, target) = ((pick(next()), next()), (pick(next()), next()));
            overlay.virtual_edges.push(edge_connector(
                index as u64,
                crate::RouteDynamicVirtualEdgeKind::CrossCountry,
                source,
                target,
                next() * 120.0,
            ));
        }
        if round % 4 == 3 {
            let mut endpoint = edge_connector(
                9,
                crate::RouteDynamicVirtualEdgeKind::Endpoint,
                (pick(next()), next()),
                (pick(next()), next()),
                next() * 60.0,
            );
            endpoint.source_edge_id = None;
            endpoint.source_fraction = None;
            endpoint.source_endpoint = Some(crate::RouteDynamicEndpointKind::Origin);
            endpoint.source_point = Some(points[0]);
            overlay.virtual_edges.push(endpoint);
        }
        overlay.refresh_diagnostics();
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            for (index, origin) in points.iter().enumerate() {
                for destination in &points {
                    if origin == destination {
                        continue;
                    }
                    // The origin endpoint connector starts at points[0].
                    if round % 4 == 3 && index != 0 {
                        continue;
                    }
                    let run = |plain: bool| {
                        dijkstra::force(plain);
                        let result = route(&compact, *origin, *destination, profile, |request| {
                            request.options.dynamic_overlay = Some(overlay.clone());
                        });
                        dijkstra::force(false);
                        result
                    };
                    let (bounded, plain) = (run(false), run(true));
                    let context =
                        format!("round {round} {profile:?} {origin:?} -> {destination:?}");
                    assert_eq!(bounded.is_some(), plain.is_some(), "{context}");
                    let (Some(bounded), Some(plain)) = (bounded, plain) else {
                        continue;
                    };
                    assert!(
                        (bounded.cost - plain.cost).abs() <= 1e-9 * plain.cost.max(1.0),
                        "{context}: bounded {} vs Dijkstra {}",
                        bounded.cost,
                        plain.cost
                    );
                    compared += 1;
                    used_connector += usize::from(bounded.edge_ids.iter().any(|id| id >> 63 == 1));
                }
            }
        }
    }
    assert!(compared > 200, "{compared}");
    assert!(used_connector > 20, "{used_connector}");
}

/// Partial blocks with bypass connectors, a cross-country connector and a
/// full block on the grid (the overlay of the route parity test above).
pub(super) fn grid_overlay(graph: &RoadGraph) -> crate::RouteDynamicOverlay {
    let splits = [
        (grid_edge(graph, (1, 1), (1, 2)), 0.3, 0.6),
        (grid_edge(graph, (1, 2), (1, 1)), 0.4, 0.7),
        (grid_edge(graph, (2, 3), (3, 3)), 0.0, 0.5),
        (grid_edge(graph, (3, 2), (3, 3)), 0.45, 1.0),
        (grid_edge(graph, (2, 1), (2, 2)), 0.0, 1.0),
    ];
    let mut overlay = crate::RouteDynamicOverlay::from_blocked_ranges(
        &splits
            .iter()
            .map(|(edge_id, start, end)| crate::RouteEdgeRange {
                edge_id: *edge_id,
                start_fraction: *start,
                end_fraction: *end,
            })
            .collect::<Vec<_>>(),
    );
    for (index, (edge_id, start, end)) in splits.iter().enumerate() {
        if *start > 0.0 && *end < 1.0 {
            overlay.virtual_edges.push(edge_connector(
                index as u64,
                crate::RouteDynamicVirtualEdgeKind::RoadToRoadBypass,
                (*edge_id, *start),
                (*edge_id, *end),
                12.0,
            ));
        }
    }
    overlay.virtual_edges.push(edge_connector(
        10,
        crate::RouteDynamicVirtualEdgeKind::CrossCountry,
        (grid_edge(graph, (0, 2), (0, 3)), 0.5),
        (grid_edge(graph, (4, 1), (4, 2)), 0.5),
        25.0,
    ));
    overlay.refresh_diagnostics();
    overlay
}

/// Overlay matrices run on the patch: every cell, pairwise or in a shared
/// row, is exactly the package overlay route between its two points and the
/// reference overlay matrix cell.
#[test]
fn package_overlay_matrix_cells_equal_overlay_routes() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let overlay = grid_overlay(&graph);
    let (mut compared, mut via_connector) = (0, 0);
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        // Pairwise (few targets) and one-to-many rows (more than the cut-off).
        for (sources, targets) in [
            (grid_points(), grid_points()),
            (grid_points()[..3].to_vec(), many_grid_targets()),
        ] {
            let mut request =
                crate::RouteMatrixRequest::new(sources.clone(), targets.clone(), profile);
            request.options.max_correlation_distance_m = 60;
            request.options.dynamic_overlay = Some(overlay.clone());
            let actual = compact.matrix(request.clone());
            assert_matrix_parity(&oracle.matrix(request.clone()), &actual);
            for cell in &actual.cells {
                if cell.source_index == cell.target_index && targets.len() == sources.len() {
                    continue;
                }
                let (origin, destination) =
                    (sources[cell.source_index], targets[cell.target_index]);
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                let configure = |request: &mut LegRequest| {
                    request.options.dynamic_overlay = Some(overlay.clone());
                };
                let patched = route(&compact, origin, destination, profile, configure);
                assert_eq!(cell.cost.is_some(), patched.is_some(), "{context}");
                let (Some(cost), Some(patched)) = (cell.cost, patched) else {
                    continue;
                };
                assert!(
                    (patched.cost - cost).abs() <= 1e-6 * cost.max(1.0),
                    "{context}: matrix {cost} vs overlay route {}",
                    patched.cost
                );
                assert_eq!(cell.edge_ids, patched.edge_ids, "{context}");
                compared += 1;
                via_connector += usize::from(cell.edge_ids.iter().any(|id| id >> 63 == 1));
            }
        }
    }
    assert!(compared > 300, "{compared}");
    assert!(via_connector > 10, "{via_connector}");
}

/// An overlay of full blocks and connectors no shortest path uses changes
/// nothing beyond the blocks: overlay matrices equal the reference overlay
/// matrix cell for cell, and the package matrix with the same edges blocked
/// by id.
#[test]
fn package_overlay_matrix_with_irrelevant_patch_matches_reference() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let blocked = [
        grid_edge(&graph, (2, 1), (2, 2)),
        grid_edge(&graph, (1, 3), (2, 3)),
    ];
    let mut overlay = crate::RouteDynamicOverlay::from_blocked_ranges(
        &blocked
            .iter()
            .map(|edge_id| crate::RouteEdgeRange {
                edge_id: *edge_id,
                start_fraction: 0.0,
                end_fraction: 1.0,
            })
            .collect::<Vec<_>>(),
    );
    overlay.virtual_edges.push(edge_connector(
        1,
        crate::RouteDynamicVirtualEdgeKind::CrossCountry,
        (grid_edge(&graph, (0, 2), (0, 3)), 0.5),
        (grid_edge(&graph, (3, 1), (3, 2)), 0.4),
        1e7,
    ));
    overlay.refresh_diagnostics();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for (sources, targets) in [
            (grid_points(), grid_points()),
            (grid_points()[..3].to_vec(), many_grid_targets()),
        ] {
            let mut request =
                crate::RouteMatrixRequest::new(sources.clone(), targets.clone(), profile);
            request.options.max_correlation_distance_m = 60;
            let mut by_id = request.clone();
            by_id.options.blocked_edge_ids.extend(blocked);
            request.options.dynamic_overlay = Some(overlay.clone());
            let expected = oracle.matrix(request.clone());
            let actual = compact.matrix(request);
            assert_matrix_parity(&expected, &actual);
            let by_id = compact.matrix(by_id);
            for (left, right) in by_id.cells.iter().zip(&actual.cells) {
                let cell = (left.source_index, left.target_index);
                assert_eq!(left.status, right.status, "{profile:?} {cell:?}");
                let (Some(left), Some(right)) = (left.cost, right.cost) else {
                    continue;
                };
                assert!(
                    (left - right).abs() <= 1e-6 * left.max(1.0),
                    "{profile:?} {cell:?}: blocked by id {left} vs overlay {right}"
                );
            }
        }
    }
}

/// An isochrone with full blocks and connectors no reachable path uses,
/// attached inside unsplit edges (so those edges are also reached in
/// fragments): exactly the reference isochrone with the same edges blocked.
#[test]
fn package_overlay_isochrone_with_irrelevant_patch_matches_reference() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let blocked = [
        grid_edge(&graph, (2, 2), (2, 3)),
        grid_edge(&graph, (1, 3), (2, 3)),
    ];
    let mut overlay = crate::RouteDynamicOverlay::from_blocked_ranges(
        &blocked
            .iter()
            .map(|edge_id| crate::RouteEdgeRange {
                edge_id: *edge_id,
                start_fraction: 0.0,
                end_fraction: 1.0,
            })
            .collect::<Vec<_>>(),
    );
    for (index, (from, to)) in [
        (((2, 3), (2, 4)), ((3, 2), (3, 3))),
        (((1, 2), (1, 3)), ((2, 4), (3, 4))),
        (((3, 3), (2, 3)), ((2, 1), (1, 1))),
    ]
    .into_iter()
    .enumerate()
    {
        overlay.virtual_edges.push(edge_connector(
            index as u64,
            crate::RouteDynamicVirtualEdgeKind::CrossCountry,
            (grid_edge(&graph, from.0, from.1), 0.35),
            (grid_edge(&graph, to.0, to.1), 0.6),
            1e7,
        ));
    }
    overlay.refresh_diagnostics();
    for (profile, limits) in [
        (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
        (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
    ] {
        let mut blocked_by_id = grid_isochrone_request(profile, limits);
        blocked_by_id.options.blocked_edge_ids.extend(blocked);
        let expected = oracle.isochrone(blocked_by_id).unwrap();
        let mut request = grid_isochrone_request(profile, limits);
        request.options.dynamic_overlay = Some(overlay.clone());
        let actual = compact.isochrone(request).unwrap();
        assert_isochrone_parity(&expected, &actual, &format!("{profile:?}"));
        let plain = compact
            .isochrone(grid_isochrone_request(profile, limits))
            .unwrap();
        assert_ne!(
            plain.buckets, actual.buckets,
            "{profile:?}: nothing blocked"
        );
    }
}

/// Isochrones on the patch: partial blocks only remove reach (every unsplit
/// edge reached is reached without the overlay too, and no crossing lies in
/// a blocked range), and a cheap connector out of the reached area extends
/// it to edges the plain isochrone never reaches.
#[test]
fn package_overlay_isochrones_follow_splits_and_connectors() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let splits = [
        (grid_edge(&graph, (2, 2), (2, 3)), 0.3, 0.6),
        (grid_edge(&graph, (2, 3), (2, 2)), 0.2, 0.5),
        (grid_edge(&graph, (1, 3), (2, 3)), 0.5, 1.0),
        (grid_edge(&graph, (2, 3), (3, 3)), 0.0, 0.4),
    ];
    let overlay = crate::RouteDynamicOverlay::from_blocked_ranges(
        &splits
            .iter()
            .map(|(edge_id, start, end)| crate::RouteEdgeRange {
                edge_id: *edge_id,
                start_fraction: *start,
                end_fraction: *end,
            })
            .collect::<Vec<_>>(),
    );
    let far = grid_edge(&graph, (4, 0), (4, 1));
    // From just ahead of the origin (on the origin's edge) to a far corner.
    let mut connected = crate::RouteDynamicOverlay::default();
    for (index, edge) in [
        grid_edge(&graph, (2, 2), (2, 3)),
        grid_edge(&graph, (2, 3), (2, 2)),
    ]
    .into_iter()
    .enumerate()
    {
        connected.virtual_edges.push(edge_connector(
            index as u64,
            crate::RouteDynamicVirtualEdgeKind::CrossCountry,
            (edge, 0.8),
            (far, 0.1),
            1.0,
        ));
    }
    connected.refresh_diagnostics();
    let split_ids = splits.iter().map(|split| split.0).collect::<Vec<_>>();
    for (profile, limits) in [
        (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
        (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
    ] {
        let plain = compact
            .isochrone(grid_isochrone_request(profile, limits))
            .unwrap();
        let isochrone = |overlay: &crate::RouteDynamicOverlay| {
            let mut request = grid_isochrone_request(profile, limits);
            request.options.dynamic_overlay = Some(overlay.clone());
            compact.isochrone(request).unwrap()
        };
        let split = isochrone(&overlay);
        assert_ne!(
            plain.buckets, split.buckets,
            "{profile:?}: splits changed nothing"
        );
        for (plain, split) in plain.buckets.iter().zip(&split.buckets) {
            let bucket = format!("{profile:?} {:?} {}", plain.metric, plain.contour);
            for edge in &split.edge_ids {
                assert!(
                    split_ids.contains(edge) || plain.edge_ids.contains(edge),
                    "{bucket}: edge {edge} reached only with blocks"
                );
            }
            for fragment in &split.boundary_fragments {
                let Some((_, start, end)) = splits.iter().find(|s| s.0 == fragment.edge_id) else {
                    continue;
                };
                let (low, high) = (
                    fragment.start_fraction.min(fragment.end_fraction),
                    fragment.start_fraction.max(fragment.end_fraction),
                );
                assert!(
                    high <= start + 1e-9 || low >= end - 1e-9,
                    "{bucket}: crossing {low}..{high} inside blocked {start}..{end}"
                );
            }
        }
        let extended = isochrone(&connected);
        assert!(
            extended
                .buckets
                .iter()
                .zip(&plain.buckets)
                .any(|(extended, plain)| extended.edge_ids.contains(&far)
                    && !plain.edge_ids.contains(&far)),
            "{profile:?}: the connector did not extend the isochrone"
        );
        for (plain, extended) in plain.buckets.iter().zip(&extended.buckets) {
            for edge in &plain.edge_ids {
                assert!(extended.edge_ids.contains(edge), "{profile:?}: lost {edge}");
            }
        }
    }
}

/// An isochrone from several origins reaches, within a cost contour, exactly
/// the edges any one of them reaches alone (each origin's approach costs are
/// its own), on the package, the patch and the reference alike.
#[test]
fn multi_origin_isochrones_reach_what_any_origin_reaches() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    // About 33 m inside the grid's bottom and top rows, far from the first
    // origin (which lies on a street): their nearest candidates cost no
    // approach only when approaches are per origin.
    let more = [GeoPoint::new(0.0003, 0.0008), GeoPoint::new(0.0041, 0.0046)];
    let overlay = unused_connector_overlay(&graph);
    for (profile, limits) in [
        (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
        (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
    ] {
        let single = |origin: GeoPoint| {
            let mut request = grid_isochrone_request(profile, limits);
            request.origin = origin;
            compact.isochrone(request).unwrap()
        };
        let mut request = grid_isochrone_request(profile, limits);
        let singles = std::iter::once(request.origin)
            .chain(more)
            .map(single)
            .collect::<Vec<_>>();
        request.origins = more.map(crate::RouteIsochroneOrigin::new).to_vec();
        let multi = compact.isochrone(request.clone()).unwrap();
        assert_eq!(multi.origin, singles[0].origin, "{profile:?}");
        assert_eq!(
            multi.origins,
            [singles[1].origin.clone(), singles[2].origin.clone()],
            "{profile:?}"
        );
        for (index, bucket) in multi.buckets.iter().enumerate() {
            let alone = singles
                .iter()
                .flat_map(|single| single.buckets[index].edge_ids.iter().copied())
                .collect::<std::collections::BTreeSet<_>>();
            if bucket.metric == crate::RouteIsochroneMetric::Cost {
                assert_eq!(
                    bucket.edge_ids,
                    alone.into_iter().collect::<Vec<_>>(),
                    "{profile:?}: cost {}",
                    bucket.contour
                );
            }
            // More origins reach at least as far as the first alone, and
            // farther within the smallest contour.
            let first = singles[0].buckets[index].edge_ids.len();
            assert!(
                bucket.edge_ids.len() >= first && (index > 0 || bucket.edge_ids.len() > first),
                "{profile:?} {:?} {}",
                bucket.metric,
                bucket.contour
            );
        }
        let expected = oracle.isochrone(request.clone()).unwrap();
        assert_eq!(expected.origins, multi.origins);
        assert_isochrone_parity(&expected, &multi, &format!("{profile:?}"));
        request.options.dynamic_overlay = Some(overlay.clone());
        let patched = compact.isochrone(request).unwrap();
        assert_eq!(patched.origins, multi.origins);
        assert_isochrone_parity(&multi, &patched, &format!("{profile:?} patch"));
    }
}

/// An origin trapped inside a destination-only ring contributes its relaxed
/// isochrone, as it would alone, while an origin outside keeps the strict
/// one: the isochrone of both reaches within a cost contour exactly what
/// either reaches alone, on the package, the patch and the reference.
#[test]
fn a_trapped_origin_of_several_leaves_its_ring_as_it_would_alone() {
    let dir = tempdir().unwrap();
    let graph = grid_with_private_ring();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let overlay = unused_connector_overlay(&graph);
    // On the corner's top edge, inside the ring, and on the far side.
    let (inside, outside) = (grid_points()[0], GeoPoint::new(0.0041, 0.0046));
    let profile = MobilityProfile::Wheeled;
    let limits = [20.0, 45.0, 90.0];
    let single = |origin: GeoPoint| {
        let mut request = grid_isochrone_request(profile, limits);
        request.origin = origin;
        compact.isochrone(request).unwrap()
    };
    let (alone_inside, alone_outside) = (single(inside), single(outside));
    let mut request = grid_isochrone_request(profile, limits);
    request.origin = inside;
    request.origins = vec![crate::RouteIsochroneOrigin::new(outside)];
    let both = compact.isochrone(request.clone()).unwrap();
    for (index, bucket) in both.buckets.iter().enumerate() {
        let context = format!("{:?} {}", bucket.metric, bucket.contour);
        let alone = alone_inside.buckets[index]
            .edge_ids
            .iter()
            .chain(&alone_outside.buckets[index].edge_ids)
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        if bucket.metric == crate::RouteIsochroneMetric::Cost {
            assert_eq!(
                bucket.edge_ids,
                alone.into_iter().collect::<Vec<_>>(),
                "{context}"
            );
        }
        // The inside origin leaves its ring.
        for edge in &alone_inside.buckets[index].edge_ids {
            assert!(bucket.edge_ids.contains(edge), "{context}: lost {edge}");
        }
    }
    let expected = oracle.isochrone(request.clone()).unwrap();
    assert_isochrone_parity(&expected, &both, "both");
    let mut patched = request.clone();
    patched.options.dynamic_overlay = Some(overlay.clone());
    let patched = compact.isochrone(patched).unwrap();
    assert_isochrone_parity(&both, &patched, "both patch");

    // Ordered by time, with a later start outside and each edge's origin
    // named, the trapped origin's relaxed search merges the same way.
    request.order = crate::RouteIsochroneOrder::Time;
    request.include_origins = true;
    request.origins[0].start_offset_s = Some(5.0);
    let timed = compact.isochrone(request.clone()).unwrap();
    let named = timed
        .buckets
        .iter()
        .flat_map(|bucket| &bucket.edge_origins)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(named.len(), 2, "{named:?}");
    let expected = oracle.isochrone(request.clone()).unwrap();
    assert_isochrone_origin_parity(&expected, &timed, "timed");
    request.options.dynamic_overlay = Some(overlay);
    let patched = compact.isochrone(request).unwrap();
    assert_isochrone_origin_parity(&timed, &patched, "timed patch");
}

/// A connector far costlier than any grid contour: it sends an isochrone
/// through the patch without changing what it reaches.
pub(super) fn unused_connector_overlay(graph: &RoadGraph) -> crate::RouteDynamicOverlay {
    let mut overlay = crate::RouteDynamicOverlay::default();
    overlay.virtual_edges.push(edge_connector(
        0,
        crate::RouteDynamicVirtualEdgeKind::CrossCountry,
        (grid_edge(graph, (1, 1), (1, 2)), 0.5),
        (grid_edge(graph, (3, 3), (3, 4)), 0.5),
        1e7,
    ));
    overlay.refresh_diagnostics();
    overlay
}

/// [`assert_isochrone_parity`], and the same origin for every edge.
fn assert_isochrone_origin_parity(
    expected: &crate::RouteIsochroneResult,
    actual: &crate::RouteIsochroneResult,
    context: &str,
) {
    assert_isochrone_parity(expected, actual, context);
    for (expected, actual) in expected.buckets.iter().zip(&actual.buckets) {
        assert_eq!(
            expected.edge_origins, actual.edge_origins,
            "{context} {:?} {}",
            expected.metric, expected.contour
        );
    }
}

/// Ordered by time, the package, the patch and the reference agree, and
/// every time contour reaches at least what the cost-ordered one does (each
/// edge along its fastest path is no slower than along its cheapest).
#[test]
fn time_ordered_isochrones_match_reference_and_reach_at_least_as_far() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let overlay = unused_connector_overlay(&graph);
    for (profile, limits) in [
        (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
        (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
    ] {
        let by_cost = compact
            .isochrone(grid_isochrone_request(profile, limits))
            .unwrap();
        let mut request = grid_isochrone_request(profile, limits);
        request.order = crate::RouteIsochroneOrder::Time;
        let by_time = compact.isochrone(request.clone()).unwrap();
        for (cost, time) in by_cost.buckets.iter().zip(&by_time.buckets) {
            if time.metric != crate::RouteIsochroneMetric::TimeSeconds {
                continue;
            }
            for edge in &cost.edge_ids {
                assert!(
                    time.edge_ids.contains(edge),
                    "{profile:?} {}: {edge} only by cost",
                    time.contour
                );
            }
        }
        let expected = oracle.isochrone(request.clone()).unwrap();
        assert_isochrone_parity(&expected, &by_time, &format!("{profile:?} time"));
        request.options.dynamic_overlay = Some(overlay.clone());
        let patched = compact.isochrone(request).unwrap();
        assert_isochrone_parity(&by_time, &patched, &format!("{profile:?} time patch"));
    }
}

/// Ordered by time, an origin that starts `offset` seconds later reaches
/// within a time contour `T` what it reaches alone within `T - offset`; the
/// isochrone of several origins is the union of those, and each edge is
/// attributed to an origin that reaches it within its share.
#[test]
fn start_offsets_shorten_an_origins_time_contours_and_edges_name_their_origin() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let overlay = unused_connector_overlay(&graph);
    let more = [GeoPoint::new(0.0003, 0.0008), GeoPoint::new(0.0041, 0.0046)];
    for (profile, limits, offset) in [
        (MobilityProfile::Wheeled, [20.0, 45.0, 90.0], 10.0),
        (MobilityProfile::OnFoot, [60.0, 150.0, 300.0], 30.0),
    ] {
        let offsets = [0.0, offset, 0.0];
        let mut request = grid_isochrone_request(profile, limits);
        request.order = crate::RouteIsochroneOrder::Time;
        request.include_origins = true;
        // Each origin alone, its time contours shortened by its offset.
        let singles = std::iter::once(request.origin)
            .chain(more)
            .zip(offsets)
            .map(|(origin, offset)| {
                let mut single = request.clone();
                single.origin = origin;
                for contour in &mut single.contours {
                    if contour.metric == crate::RouteIsochroneMetric::TimeSeconds {
                        contour.contour -= offset;
                    }
                }
                compact.isochrone(single).unwrap()
            })
            .collect::<Vec<_>>();
        request.origins = more
            .iter()
            .zip(&offsets[1..])
            .map(|(point, offset)| crate::RouteIsochroneOrigin {
                point: *point,
                start_offset_s: Some(*offset),
            })
            .collect();
        let multi = compact.isochrone(request.clone()).unwrap();
        for (index, bucket) in multi.buckets.iter().enumerate() {
            let context = format!("{profile:?} {:?} {}", bucket.metric, bucket.contour);
            assert_eq!(
                bucket.edge_origins.len(),
                bucket.edge_ids.len(),
                "{context}"
            );
            for (edge, origin) in bucket.edge_ids.iter().zip(&bucket.edge_origins) {
                assert!(
                    singles[*origin as usize].buckets[index]
                        .edge_ids
                        .contains(edge),
                    "{context}: {edge} named origin {origin}, which does not reach it"
                );
            }
            for fragment in &bucket.boundary_fragments {
                assert!(
                    fragment.origin.is_some_and(|origin| origin < 3),
                    "{context}"
                );
            }
            if bucket.metric != crate::RouteIsochroneMetric::TimeSeconds {
                continue;
            }
            let union = singles
                .iter()
                .flat_map(|single| single.buckets[index].edge_ids.iter().copied())
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(
                bucket.edge_ids,
                union.into_iter().collect::<Vec<_>>(),
                "{context}"
            );
            // Within the widest time contour, every origin reaches some
            // edge first.
            if index == 2 {
                let named = bucket
                    .edge_origins
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>();
                assert_eq!(named.len(), 3, "{context}: {named:?}");
            }
        }
        let expected = oracle.isochrone(request.clone()).unwrap();
        assert_isochrone_origin_parity(&expected, &multi, &format!("{profile:?}"));
        let mut patched = request.clone();
        patched.options.dynamic_overlay = Some(overlay.clone());
        let patched = compact.isochrone(patched).unwrap();
        assert_isochrone_origin_parity(&multi, &patched, &format!("{profile:?} patch"));

        // Without `includeOrigins`, nothing names an origin.
        request.include_origins = false;
        let plain = compact.isochrone(request).unwrap();
        for (plain, named) in plain.buckets.iter().zip(&multi.buckets) {
            assert!(plain.edge_origins.is_empty());
            assert_eq!(plain.edge_ids, named.edge_ids);
            assert!(plain.boundary_fragments.iter().all(|f| f.origin.is_none()));
        }
    }
}

/// Streets around the corner of four detail tiles (lat 0, lng 0): curved
/// two-way and one-way ways, a closed loop, a long diagonal crossing tile
/// boundaries, a footway, a named primary with a ref, and a bridge on layer 1.
fn correlation_graph() -> RoadGraph {
    let mut builder = RoadGraphBuilder::new("compact-correlation");
    type Way = (Vec<(f64, f64)>, Vec<i64>, RoadType, DirectionalAccess);
    let ways: Vec<Way> = vec![
        (
            vec![
                (-0.0010, -0.0012),
                (-0.0004, -0.0003),
                (0.0003, 0.0002),
                (0.0009, 0.0011),
            ],
            vec![1, 0, 0, 2],
            RoadType::Primary,
            DirectionalAccess::Both,
        ),
        (
            vec![(0.0009, 0.0011), (0.0012, 0.0004), (0.0011, -0.0006)],
            vec![2, 0, 3],
            RoadType::Residential,
            DirectionalAccess::Forward,
        ),
        (
            vec![(0.0011, -0.0006), (-0.0010, -0.0012)],
            vec![3, 1],
            RoadType::Residential,
            DirectionalAccess::Both,
        ),
        // Closed loop at node 2.
        (
            vec![
                (0.0009, 0.0011),
                (0.0014, 0.0016),
                (0.0017, 0.0010),
                (0.0009, 0.0011),
            ],
            vec![2, 0, 0, 2],
            RoadType::Residential,
            DirectionalAccess::Both,
        ),
        // Long diagonal across the tile corner.
        (
            vec![(-0.0030, 0.0025), (0.0028, -0.0031)],
            vec![4, 5],
            RoadType::Secondary,
            DirectionalAccess::Both,
        ),
        (
            vec![(0.0028, -0.0031), (0.0011, -0.0006)],
            vec![5, 3],
            RoadType::Path,
            DirectionalAccess::Both,
        ),
        (
            vec![(-0.0030, 0.0025), (-0.0004, -0.0003)],
            vec![4, 6],
            RoadType::Track,
            DirectionalAccess::Both,
        ),
    ];
    for (index, (points, nodes, road_type, directional_access)) in ways.into_iter().enumerate() {
        let highway = match road_type {
            RoadType::Primary => "primary",
            RoadType::Secondary => "secondary",
            RoadType::Path => "footway",
            RoadType::Track => "track",
            _ => "residential",
        };
        builder.push_way(RoutableWay {
            osm_way_id: 100 + index as i64,
            source_node_ids: nodes
                .iter()
                .map(|node| (*node != 0).then_some(*node))
                .collect(),
            points,
            road_type,
            directional_access,
            highway: Some(highway.into()),
            name: (index % 3 == 0).then(|| format!("Street  {index}").into()),
            ref_name: (index == 0).then(|| "79".into()),
            layer: (index == 4).then(|| "1".into()),
            level: (index == 5).then(|| "0;1".into()),
            has_bridge: index == 4,
            service: (index == 2).then(|| "alley".into()),
            is_roundabout: index == 3,
            surface: (index == 1).then(|| "gravel".into()),
            maxspeed: (index == 0).then(|| "50".into()),
            ..Default::default()
        });
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

/// Correlation runs only on the package, so its inputs are checked against
/// the road graph it was built from: the edges the correlation sections select
/// around a point, each candidate's cheap-check fields and geometry, and the
/// reach counts and opposing edges read for accepted candidates.
#[test]
fn package_correlation_inputs_match_road_graph() {
    let dir = tempdir().unwrap();
    for (name, graph) in [("grid", grid_graph()), ("correlation", correlation_graph())] {
        let archive = dir.path().join(format!("{name}.mrt"));
        let reader = persist(&graph, &archive);
        let access = reader.access();
        let package = reader.package.clone();
        let view = PackageGraphView::new(package.clone());
        let request = view.request();
        let mut found = 0;
        // Includes points exactly on the tile corner (lat 0, lng 0).
        for row in 0..18 {
            for col in 0..18 {
                let point = GeoPoint::new(
                    -0.0035 + f64::from(row) * 0.0005,
                    -0.0035 + f64::from(col) * 0.0005,
                );
                for max_distance_m in [20, 250] {
                    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
                        let context = format!("{name}: {point:?} {max_distance_m} m {profile:?}");
                        let selected = request.correlation_edges(point, max_distance_m, profile);
                        let offered = access.candidate_edges_near(point, max_distance_m);
                        for edge in &selected {
                            let record = offered
                                .iter()
                                .find(|record| record.edge.edge_id == edge.edge_id)
                                .unwrap_or_else(|| {
                                    panic!("{context}: edge {} not offered", edge.edge_id)
                                });
                            assert_eq!(
                                edge.accessible,
                                record.edge.mobility_mode_mask & profile.mobility_mode_mask() != 0,
                                "{context}: edge {}",
                                edge.edge_id
                            );
                            assert_eq!(
                                edge.component_size,
                                access.component_size_for_node(record.source.id),
                                "{context}: edge {}",
                                edge.edge_id
                            );
                            assert_eq!(edge.layer, record.shared_info.layer, "{context}");
                            assert_eq!(edge.level, record.shared_info.level, "{context}");
                            assert_eq!(
                                edge.geometry,
                                wayfarer_package::directed_geometry(
                                    record.shared_info,
                                    record.edge.traversal_direction
                                ),
                                "{context}: edge {}",
                                edge.edge_id
                            );
                        }
                        // The road graph's segment index has no detail-cell
                        // filter and may offer more edges, but every edge
                        // within reach must be selected.
                        for record in &offered {
                            let geometry = wayfarer_package::directed_geometry(
                                record.shared_info,
                                record.edge.traversal_direction,
                            );
                            let within = crate::correlator::snap_distance_m(point, &geometry)
                                .is_some_and(|distance| distance <= f64::from(max_distance_m));
                            if within {
                                found += 1;
                                assert!(
                                    selected
                                        .iter()
                                        .any(|edge| edge.edge_id == record.edge.edge_id),
                                    "{context}: edge {} within reach but not selected",
                                    record.edge.edge_id
                                );
                            }
                        }
                    }
                }
            }
        }
        assert!(found > 0, "{name}: no point was within reach of a road");
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            let mut reach =
                wayfarer_package::request::ReachCounter::new(package.file(), profile, 64);
            for edge in graph.graph.edge_weights() {
                let raw = view.raw_edge_index_for_edge_id(edge.edge_id).unwrap();
                let record = access.edge_by_id(edge.edge_id).unwrap();
                let context = format!("{name}: edge {} {profile:?}", edge.edge_id);
                assert_eq!(
                    reach.count(raw, true),
                    access.outbound_reach_edge_count(record.target.id, profile, 64),
                    "{context}"
                );
                assert_eq!(
                    reach.count(raw, false),
                    access.inbound_reach_edge_count(record.source.id, profile, 64),
                    "{context}"
                );
                assert_eq!(
                    view.opposing_edge_id(edge.edge_id),
                    access.opposing_edge_id(edge.edge_id),
                    "{context}"
                );
            }
        }
    }
}

#[test]
fn reach_counter_matches_reach_edge_count() {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("grid.mrt");
    let reader = persist(&grid_graph(), &archive);
    let graph = reader.package.clone();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for cap in [0, 1, 5, 64] {
            let mut counter =
                wayfarer_package::request::ReachCounter::new(graph.file(), profile, cap);
            for raw in 0..graph.counts().edge_count {
                for outgoing in [true, false] {
                    assert_eq!(
                        counter.count(raw, outgoing),
                        graph.reach_edge_count(raw as u32, profile, cap, outgoing),
                        "{profile:?} cap {cap} raw {raw} outgoing {outgoing}"
                    );
                }
            }
        }
    }
}

/// The road graph's junction count at `node_id`: edges leaving (or entering)
/// it over a shared info not in `excluded`.
fn junction_count(
    access: &GraphAccess<'_>,
    node_id: i64,
    excluded: &[u64],
    outgoing: bool,
) -> Option<usize> {
    let edges = if outgoing {
        access.outgoing_edges_from_node_id(node_id)
    } else {
        access.incoming_edges_to_node_id(node_id)
    }?;
    Some(
        edges
            .into_iter()
            .filter(|record| !excluded.contains(&record.edge.shared_edge_info_id))
            .count(),
    )
}

#[test]
fn leg_records_match_road_graph_records() {
    let dir = tempdir().unwrap();
    for (name, graph) in [("grid", grid_graph()), ("correlation", correlation_graph())] {
        let archive = dir.path().join(format!("{name}.mrt"));
        let reader = persist(&graph, &archive);
        let access = reader.access();
        let graph = reader.package.clone();
        let view = graph.file().request_view().unwrap();
        let g = graph.view();
        for edge in 0..graph.counts().edge_count as u32 {
            let mut expected = access
                .edge_by_id(g.edge_id(edge as usize))
                .unwrap()
                .to_view_edge();
            // Packages store no road hierarchy tier (nothing routes on it).
            expected.edge.hierarchy_tier = None;
            std::sync::Arc::make_mut(&mut expected.shared_info).hierarchy_tier = None;
            let actual = view.leg_record(edge).unwrap();
            let context = format!("{name} edge {}", expected.edge.edge_id);
            // Every field legs, costing and guidance read.
            assert_eq!(actual.shared_info, expected.shared_info, "{context}");
            assert_eq!(actual.osm_way_id, expected.osm_way_id, "{context}");
            assert_eq!(actual.geometry, expected.geometry, "{context}");
            assert_eq!(actual.raw_edge_index, edge as usize, "{context}");
            let (a, e) = (&actual.edge, &expected.edge);
            assert_eq!(
                (
                    a.edge_id,
                    a.shared_edge_info_id,
                    a.distance_m,
                    a.traversal_direction,
                    a.start_heading_deg,
                    a.end_heading_deg,
                    a.inferred_speed_kph,
                    a.opposing_edge_id,
                    a.hierarchy_tier,
                ),
                (
                    e.edge_id,
                    e.shared_edge_info_id,
                    e.distance_m,
                    e.traversal_direction,
                    e.start_heading_deg,
                    e.end_heading_deg,
                    e.inferred_speed_kph,
                    e.opposing_edge_id,
                    e.hierarchy_tier,
                ),
                "{context}"
            );
            for profile in [
                MobilityProfile::Wheeled,
                MobilityProfile::Tracked,
                MobilityProfile::Emergency,
                MobilityProfile::OnFoot,
                MobilityProfile::Legged,
            ] {
                assert_eq!(
                    a.mobility_mode_mask & profile.mobility_mode_mask() != 0,
                    e.mobility_mode_mask & profile.mobility_mode_mask() != 0,
                    "{context} {profile:?}"
                );
            }
            for (actual, expected) in [
                (&actual.source, &expected.source),
                (&actual.target, &expected.target),
            ] {
                assert_eq!(
                    (
                        actual.id,
                        actual.lat,
                        actual.lng,
                        actual.roundabout_exit_count
                    ),
                    (
                        expected.id,
                        expected.lat,
                        expected.lng,
                        expected.roundabout_exit_count
                    ),
                    "{context}"
                );
            }
            // Junction counts with the exclusions legs pass.
            for excluded in [
                vec![],
                vec![e.shared_edge_info_id],
                vec![e.shared_edge_info_id, e.shared_edge_info_id + 1],
            ] {
                assert_eq!(
                    Some(view.junction_edge_count(edge, &excluded, true)),
                    junction_count(&access, expected.source.id, &excluded, true),
                    "{context} outgoing {excluded:?}"
                );
                assert_eq!(
                    Some(view.junction_edge_count(edge, &excluded, false)),
                    junction_count(&access, expected.source.id, &excluded, false),
                    "{context} incoming {excluded:?}"
                );
            }
            assert_eq!(view.edge_for_id(e.edge_id), Some(edge), "{context}");
            for node in [view.edge_source(edge), view.edge_target(edge)] {
                let id = if node == view.edge_source(edge) {
                    expected.source.id
                } else {
                    expected.target.id
                };
                assert_eq!(
                    view.component_id(node),
                    access.component_id_for_node(id),
                    "{context}"
                );
            }
        }
    }
}

/// O-S-A-B-C-T with a slightly longer second way onto A (S-Y-A) and a long
/// detour B-D-C, and a wheeled complex restriction S-A, A-B -> B-C.
fn one_label_trap_graph() -> RoadGraph {
    let mut builder = RoadGraphBuilder::new("one-label-trap");
    let residential = RoadType::Residential;
    let both = DirectionalAccess::Both;
    let (o, s, a, b, c, t) = (
        (0.0, 0.0),
        (0.0, 0.001),
        (0.0, 0.002),
        (0.0, 0.003),
        (0.0, 0.004),
        (0.0, 0.005),
    );
    let (y, d) = ((0.0005, 0.0015), (-0.003, 0.0035));
    for (id, from, to, from_node, to_node) in [
        (1, o, s, 1, 2),
        (2, s, a, 2, 3),
        (3, a, b, 3, 4),
        (4, b, c, 4, 5),
        (5, c, t, 5, 6),
        (6, s, y, 2, 7),
        (7, y, a, 7, 3),
        (8, b, d, 4, 8),
        (9, d, c, 8, 5),
    ] {
        builder.push_way(way(id, from, to, from_node, to_node, residential, both));
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    let s_a = edge_between(&graph, 2, 2, 3);
    let a_b = edge_between(&graph, 3, 3, 4);
    let b_c = edge_between(&graph, 4, 4, 5);
    graph.set_resolved_restrictions(vec![ResolvedEdgeRestriction::Complex {
        relation_id: 90,
        restriction: "no_straight_on".into(),
        from_edge_id: s_a,
        to_edge_id: b_c,
        via_edge_ids: vec![a_b],
        osm_mode_mask: OsmMode::MOTOR_VEHICLE,
        mobility_mode_mask: MobilityMode::WHEELED,
    }]);
    graph
}

/// The cheapest way onto A-B comes from S-A, the start of the forbidden
/// sequence, so B-C is closed to it, and the dearer way from Y-A that may
/// continue must be kept: one label per edge dropped it and detoured via D
/// (the reference without a path context still does). Labels keyed by
/// restriction state keep both, so every search finds the legal, cheaper
/// route through Y that the exact reference finds: routes (bidirectional and
/// forward only), matrices in every mode, isochrones and overlays.
#[test]
fn restriction_states_keep_a_dearer_legal_continuation() {
    use super::search::patch::dijkstra;
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let graph = one_label_trap_graph();
    let reader = persist(&graph, &dir.path().join("trap.mrt"));
    let (one_label, compact) = engines(&reader);
    let exact = reader.reference().with_path_context(2);
    let (origin, destination) = (GeoPoint::new(0.0, 0.0002), GeoPoint::new(0.0, 0.0045));
    let y_a = edge_between(&graph, 7, 7, 3);
    let b_d = edge_between(&graph, 8, 4, 8);
    let profile = MobilityProfile::Wheeled;

    let expected = route(&exact, origin, destination, profile, |_| {}).unwrap();
    assert!(expected.edge_ids.contains(&y_a), "{:?}", expected.edge_ids);
    assert!(!expected.edge_ids.contains(&b_d), "{:?}", expected.edge_ids);
    let detour = route(&one_label, origin, destination, profile, |_| {}).unwrap();
    assert!(detour.edge_ids.contains(&b_d), "{:?}", detour.edge_ids);
    assert!(detour.cost > expected.cost + 1.0);
    for forward_only in [false, true] {
        dijkstra::force(forward_only);
        let actual = route(&compact, origin, destination, profile, |_| {});
        dijkstra::force(false);
        let actual = actual.unwrap();
        assert_eq!(
            actual.edge_ids, expected.edge_ids,
            "forward only {forward_only}"
        );
        assert!((actual.cost - expected.cost).abs() <= 1e-6 * expected.cost);
    }
    // Walkers are not restricted: every search takes the straight way.
    let walk = route(
        &compact,
        origin,
        destination,
        MobilityProfile::OnFoot,
        |_| {},
    )
    .unwrap();
    assert!(!walk.edge_ids.contains(&y_a) && !walk.edge_ids.contains(&b_d));

    // Matrices, with enough points to search in rows.
    let points = (0..36)
        .map(|index| GeoPoint::new(0.00002, 0.0001 + 0.0048 * f64::from(index) / 35.0))
        .chain([origin, destination])
        .collect::<Vec<_>>();
    let mut request = crate::RouteMatrixRequest::new(points.clone(), points.clone(), profile);
    request.options.max_correlation_distance_m = 60;
    let reference = exact.matrix(request.clone());
    let cell = reference
        .cells
        .iter()
        .find(|cell| cell.source_index == 36 && cell.target_index == 37)
        .unwrap();
    assert!((cell.cost.unwrap() - expected.cost).abs() <= 1e-6 * expected.cost);
    for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
        test_mode::set(Some(mode));
        let actual = compact.matrix(request.clone());
        test_mode::set(None);
        assert_matrix_parity(&reference, &actual);
    }

    // An isochrone whose cost contour lies between the legal route and the
    // detour reaches the destination edge only through Y.
    let contour = (expected.cost + detour.cost) / 2.0;
    let mut isochrone = crate::RouteIsochroneRequest::new(
        origin,
        profile,
        vec![
            crate::RouteIsochroneContour {
                contour,
                metric: crate::RouteIsochroneMetric::Cost,
            },
            crate::RouteIsochroneContour {
                contour: contour * 0.8,
                metric: crate::RouteIsochroneMetric::TimeSeconds,
            },
        ],
    );
    isochrone.options.max_correlation_distance_m = 60;
    let reference = exact.isochrone(isochrone.clone()).unwrap();
    let one_label_reach = one_label.isochrone(isochrone.clone()).unwrap();
    let actual = compact.isochrone(isochrone.clone()).unwrap();
    assert_ne!(
        reference.buckets[0].edge_ids,
        one_label_reach.buckets[0].edge_ids
    );
    assert_isochrone_parity(&reference, &actual, "trap isochrone");

    // On an overlay patch: an unusable connector and a full block off the
    // route keep the same answers.
    let o_s = edge_between(&graph, 1, 1, 2);
    let c_t = edge_between(&graph, 5, 5, 6);
    let t_c = edge_between(&graph, 5, 6, 5);
    let mut overlay = crate::RouteDynamicOverlay::from_blocked_ranges(&[crate::RouteEdgeRange {
        edge_id: t_c,
        start_fraction: 0.0,
        end_fraction: 1.0,
    }]);
    overlay.virtual_edges.push(edge_connector(
        1,
        crate::RouteDynamicVirtualEdgeKind::CrossCountry,
        (o_s, 0.5),
        (c_t, 0.5),
        1e7,
    ));
    overlay.refresh_diagnostics();
    let configure = |request: &mut LegRequest| {
        request.options.dynamic_overlay = Some(overlay.clone());
    };
    let expected = route(&exact, origin, destination, profile, configure).unwrap();
    assert!(expected.edge_ids.contains(&y_a), "{:?}", expected.edge_ids);
    assert!(
        route(&one_label, origin, destination, profile, configure)
            .is_none_or(|detour| detour.cost > expected.cost + 1.0)
    );
    for forward_only in [false, true] {
        dijkstra::force(forward_only);
        let actual = route(&compact, origin, destination, profile, configure);
        dijkstra::force(false);
        let actual = actual.unwrap();
        assert_eq!(
            actual.edge_ids, expected.edge_ids,
            "overlay forward only {forward_only}"
        );
        assert!((actual.cost - expected.cost).abs() <= 1e-6 * expected.cost);
    }
    request.options.dynamic_overlay = Some(overlay.clone());
    let reference = exact.matrix(request.clone());
    for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
        test_mode::set(Some(mode));
        let actual = compact.matrix(request.clone());
        test_mode::set(None);
        assert_matrix_parity(&reference, &actual);
    }
    // The reference isochrone models full blocks only: block by id there.
    let mut by_id = isochrone.clone();
    by_id.options.blocked_edge_ids.insert(t_c);
    isochrone.options.dynamic_overlay = Some(overlay);
    let reference = exact.isochrone(by_id).unwrap();
    let actual = compact.isochrone(isochrone).unwrap();
    assert_isochrone_parity(&reference, &actual, "trap overlay isochrone");
}

/// Random via-way restrictions on the grid, overlapping and nested (one
/// sequence's suffix starting another's, shared prefixes, U-turns), for
/// wheeled traffic and for every ground mode: random walks, plus windows of
/// exact routes (which forbid the cheapest way through an edge, the case one
/// label per edge gets wrong). Compact routes (bidirectional and forward
/// only), matrices in every mode, isochrones and overlay routes and matrices
/// equal the exact reference's.
#[test]
fn package_searches_are_exact_under_random_complex_restrictions() {
    use super::search::patch::dijkstra;
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let mut graph = grid_graph();
    let points = grid_points()
        .into_iter()
        .chain(many_grid_targets().into_iter().step_by(9))
        .collect::<Vec<_>>();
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
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |bound: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % bound as u64) as usize
    };
    let mut restrictions = Vec::new();
    let restriction = |walk: &[u64], index: usize| ResolvedEdgeRestriction::Complex {
        relation_id: 1_000 + index as i64,
        restriction: "no_straight_on".into(),
        from_edge_id: walk[0],
        to_edge_id: walk[walk.len() - 1],
        via_edge_ids: walk[1..walk.len() - 1].to_vec(),
        osm_mode_mask: OsmMode::MOTOR_VEHICLE,
        mobility_mode_mask: if index.is_multiple_of(3) {
            MobilityMode::ALL_GROUND
        } else {
            MobilityMode::WHEELED
        },
    };
    while restrictions.len() < 30 {
        // A walk of 2 to 4 edges: required prefix, then the restricted edge.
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
        if walk.len() >= 2 {
            restrictions.push(restriction(&walk, restrictions.len()));
        }
    }
    for round in 0..3 {
        graph.set_resolved_restrictions(restrictions.clone());
        let reader = persist(&graph, &dir.path().join(format!("round-{round}.mrt")));
        let exact = reader.reference().with_path_context(4);
        for _ in 0..12 {
            let (origin, destination) = (points[below(points.len())], points[below(points.len())]);
            let profile = if below(3) == 0 {
                MobilityProfile::OnFoot
            } else {
                MobilityProfile::Wheeled
            };
            let Some(found) = route(&exact, origin, destination, profile, |_| {}) else {
                continue;
            };
            let length = 3 + below(2);
            if found.edge_ids.len() < length + 1 {
                continue;
            }
            let start = below(found.edge_ids.len() - length);
            let index = restrictions.len();
            let mut window = restriction(&found.edge_ids[start..start + length], index);
            if profile == MobilityProfile::OnFoot
                && let ResolvedEdgeRestriction::Complex {
                    mobility_mode_mask, ..
                } = &mut window
            {
                *mobility_mode_mask = MobilityMode::ALL_GROUND;
            }
            restrictions.push(window);
        }
    }
    graph.set_resolved_restrictions(restrictions);
    let reader = persist(&graph, &dir.path().join("restricted-grid.mrt"));
    let (one_label, compact) = engines(&reader);
    let exact = reader.reference().with_path_context(4);
    let overlay = grid_overlay(&graph);
    let (mut compared, mut cheaper_than_one_label) = (0, 0);
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for with_overlay in [false, true] {
            let configure = |request: &mut LegRequest| {
                if with_overlay {
                    request.options.dynamic_overlay = Some(overlay.clone());
                }
            };
            for origin in &points {
                for destination in &points {
                    if origin == destination {
                        continue;
                    }
                    let context =
                        format!("{profile:?} overlay {with_overlay} {origin:?} -> {destination:?}");
                    let expected = route(&exact, *origin, *destination, profile, configure);
                    let loose = route(&one_label, *origin, *destination, profile, configure);
                    for forward_only in [false, true] {
                        dijkstra::force(forward_only);
                        let actual = route(&compact, *origin, *destination, profile, configure);
                        dijkstra::force(false);
                        assert_eq!(expected.is_some(), actual.is_some(), "{context}");
                        let (Some(expected), Some(actual)) = (&expected, actual) else {
                            continue;
                        };
                        assert!(
                            (actual.cost - expected.cost).abs() <= 1e-4 * expected.cost.max(1.0),
                            "{context} forward only {forward_only}: exact {} vs compact {}",
                            expected.cost,
                            actual.cost
                        );
                        compared += 1;
                    }
                    if let (Some(expected), Some(loose)) = (&expected, &loose)
                        && expected.cost < loose.cost - 1e-6
                    {
                        cheaper_than_one_label += 1;
                    }
                }
            }
            // Sources off the edge ends: a matrix row counts every origin
            // candidate as traversed, where routes and the reference do not
            // count one that starts at the end of its edge.
            let mut request =
                crate::RouteMatrixRequest::new(grid_points(), many_grid_targets(), profile);
            request.options.max_correlation_distance_m = 60;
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
        let limits = match profile {
            MobilityProfile::OnFoot => [60.0, 150.0, 300.0],
            _ => [20.0, 45.0, 90.0],
        };
        for origin in grid_points() {
            let mut request = grid_isochrone_request(profile, limits);
            request.origin = origin;
            let reference = exact.isochrone(request.clone()).unwrap();
            let actual = compact.isochrone(request).unwrap();
            assert_isochrone_parity(&reference, &actual, &format!("{profile:?} {origin:?}"));
        }
    }
    eprintln!(
        "restriction parity: {compared} routes compared, {cheaper_than_one_label} pairs cheaper \
         than with one label per edge"
    );
    assert!(compared > 1000, "{compared}");
    assert!(cheaper_than_one_label > 5, "{cheaper_than_one_label}");
}

/// Complex-restriction statistics of a routing package
/// (`WAYFARER_RESTRICTION_STATS_ARCHIVE=<routing.mrt>`): restriction count
/// and prefix lengths, the automata's states, how many states overlap
/// another sequence, and the edges that may carry a non-root state.
#[test]
#[ignore = "needs WAYFARER_RESTRICTION_STATS_ARCHIVE"]
fn complex_restriction_statistics() {
    let Some(archive) = std::env::var_os("WAYFARER_RESTRICTION_STATS_ARCHIVE") else {
        return;
    };
    let archive = Path::new(&archive);
    let graph = RoutingPackage::open(archive).unwrap();
    let view = graph.view();
    let mut lengths = std::collections::BTreeMap::<usize, usize>::new();
    let mut edge_uses = std::collections::HashMap::<u32, std::collections::BTreeSet<usize>>::new();
    for row in 0..view.complex_to.len() {
        let prefix = &view.complex_prefix_pool
            [view.complex_prefix_start[row] as usize..view.complex_prefix_start[row + 1] as usize];
        *lengths.entry(prefix.len()).or_default() += 1;
        for edge in prefix.iter().chain(std::iter::once(&view.complex_to[row])) {
            edge_uses.entry(*edge).or_default().insert(row);
        }
    }
    let sharing = (0..view.complex_to.len())
        .filter(|row| {
            edge_uses
                .values()
                .any(|rows| rows.len() > 1 && rows.contains(row))
        })
        .count();
    println!(
        "complex restrictions: {}, prefix lengths {lengths:?}, sharing an edge with another: {sharing}",
        view.complex_to.len()
    );
    // `WAYFARER_RESTRICTION_STATS_EDGES=<file>`: the ids of every
    // edge in a forbidden sequence, one per line (to pick routes near them).
    if let Some(path) = std::env::var_os("WAYFARER_RESTRICTION_STATS_EDGES") {
        let mut ids = edge_uses
            .keys()
            .map(|edge| view.edge_id(*edge as usize).to_string())
            .collect::<Vec<_>>();
        ids.sort();
        std::fs::write(path, ids.join("\n")).unwrap();
    }
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let automata = view.complex_automata(view.profile_bit(profile));
        println!(
            "{profile:?}: {} restrictions, states (forward, backward) {:?}, overlapping states {:?}, member edges {}",
            automata.restriction_count(),
            automata.state_counts(),
            automata.overlapping_state_counts(),
            automata.member_count()
        );
    }
}
