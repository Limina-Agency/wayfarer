//! Reverse isochrones (travel to the origins) against the reference oracle,
//! on the package, the overlay patch and under restrictions.

use super::overlays::{grid_overlay, unused_connector_overlay};
use super::sar_stage0::{randomly_restricted_grid, sar_turn_restrictions};
use super::*;
use crate::{RouteIsochroneDirection, RouteIsochroneOrder, RouteIsochroneOrigin};

const PROFILES: [(MobilityProfile, [f64; 3]); 2] = [
    (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
    (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
];

fn reverse(mut request: crate::RouteIsochroneRequest) -> crate::RouteIsochroneRequest {
    request.direction = RouteIsochroneDirection::Reverse;
    request
}

/// The grid nodes `(row, col)` an edge of [`grid_graph`] runs between.
fn grid_edge_ends(graph: &RoadGraph, edge_id: u64) -> ((usize, usize), (usize, usize)) {
    let cell = |node: Option<i64>| {
        let index = (node.expect("grid node") - 1_000) as usize;
        (index / 10, index % 10)
    };
    let edge = graph
        .graph
        .edge_references()
        .find(|edge| edge.weight().edge_id == edge_id)
        .expect("grid edge");
    (
        cell(graph.graph.node(edge.source()).source_node_id),
        cell(graph.graph.node(edge.target()).source_node_id),
    )
}

/// The point at `fraction` along a grid edge (grid ways are straight).
fn along_grid_edge(graph: &RoadGraph, edge_id: u64, fraction: f64) -> GeoPoint {
    let ((r0, c0), (r1, c1)) = grid_edge_ends(graph, edge_id);
    GeoPoint::new(
        GRID_LAT[r0] + (GRID_LAT[r1] - GRID_LAT[r0]) * fraction,
        GRID_LNG[c0] + (GRID_LNG[c1] - GRID_LNG[c0]) * fraction,
    )
}

/// Reverse isochrones by cost and by time, from one point and from several
/// with start offsets, with and without per-edge options, match the
/// reference on the package, and without per-edge options on a patch whose
/// connector no path uses (the patch splits an edge with a blocked range
/// where the package blocks it whole, forward too); and they are not the
/// forward isochrones (the grid has a one-way street).
#[test]
fn reverse_isochrones_match_the_reference_on_the_grid() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let mut unused = unused_connector_overlay(&graph);
    // Too long for the distance contour too.
    unused.virtual_edges[0].distance_m = 1e7;
    let more = [GeoPoint::new(0.0003, 0.0008), GeoPoint::new(0.0041, 0.0046)];
    let mut compared = 0;
    for (profile, limits) in PROFILES {
        for order in [RouteIsochroneOrder::Cost, RouteIsochroneOrder::Time] {
            for several in [false, true] {
                for per_edge in [false, true] {
                    let mut request = reverse(grid_isochrone_request(profile, limits));
                    request.order = order;
                    request.include_origins = true;
                    if several {
                        request.origins = more
                            .iter()
                            .zip([5.0, 0.0])
                            .map(|(point, offset)| RouteIsochroneOrigin {
                                point: *point,
                                start_offset_s: (order == RouteIsochroneOrder::Time)
                                    .then_some(offset),
                            })
                            .collect();
                    }
                    if per_edge {
                        apply_per_edge_options(&graph, &mut request.options);
                    }
                    let context =
                        format!("{profile:?} {order:?} several {several} per-edge {per_edge}");
                    let expected = oracle.isochrone(request.clone()).unwrap();
                    let actual = compact.isochrone(request.clone()).unwrap();
                    assert_isochrone_parity(&expected, &actual, &context);
                    for (expected, actual) in expected.buckets.iter().zip(&actual.buckets) {
                        assert_eq!(expected.edge_origins, actual.edge_origins, "{context}");
                    }
                    if !per_edge {
                        let mut patched = request.clone();
                        patched.options.dynamic_overlay = Some(unused.clone());
                        let patched = compact.isochrone(patched).unwrap();
                        assert_isochrone_parity(&expected, &patched, &format!("{context} patch"));
                    }
                    let mut forward = request;
                    forward.direction = RouteIsochroneDirection::Forward;
                    let forward = compact.isochrone(forward).unwrap();
                    assert_ne!(forward.buckets, actual.buckets, "{context}");
                    compared += 1;
                }
            }
        }
    }
    assert_eq!(compared, 16);
}

/// A reverse isochrone ends its paths at the origin: the one-way street
/// into the origin's street is reached, and the street after the origin,
/// which a forward isochrone reaches, is not even touched.
#[test]
fn reverse_isochrones_arrive_along_one_way_streets() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    // Row 3 is one-way eastbound between columns 1 and 2.
    let one_way = grid_edge(&graph, (3, 1), (3, 2));
    let after = grid_edge(&graph, (3, 2), (3, 3));
    let beyond = grid_edge(&graph, (3, 3), (3, 4));
    let mut request = grid_isochrone_request(MobilityProfile::Wheeled, [20.0, 45.0, 90.0]);
    request.origin = along_grid_edge(&graph, after, 0.05);
    request.contours = vec![crate::RouteIsochroneContour {
        contour: 20.0,
        metric: crate::RouteIsochroneMetric::TimeSeconds,
    }];
    let touches = |result: &crate::RouteIsochroneResult, edge: u64| {
        let bucket = &result.buckets[0];
        bucket.edge_ids.contains(&edge)
            || bucket
                .boundary_fragments
                .iter()
                .any(|fragment| fragment.edge_id == edge)
    };
    let forward = compact.isochrone(request.clone()).unwrap();
    let backward = compact.isochrone(reverse(request)).unwrap();
    assert!(touches(&backward, one_way));
    assert!(touches(&forward, beyond));
    assert!(!touches(&backward, beyond));
    // Boundary fragments run against the edge: the contour is reached
    // nearer the edge's start than where the fragment starts.
    assert!(!backward.buckets[0].boundary_fragments.is_empty());
    for fragment in &backward.buckets[0].boundary_fragments {
        assert!(
            fragment.end_fraction <= fragment.start_fraction,
            "{fragment:?}"
        );
        assert!(fragment.start_metric <= 20.0);
    }
}

/// Under random simple and complex restrictions, banned or penalised, the
/// reverse isochrone matches the exact reference (labels per path context).
/// On a patch whose connector no path uses, time and cost contours reach the
/// same edges (the patch's extra labels on the connector's edges add
/// crossings, and its short connector distance reach, forward too).
#[test]
fn reverse_isochrones_are_exact_under_restrictions() {
    let dir = tempdir().unwrap();
    let graph = randomly_restricted_grid(0x7e57_ab1e_5eed_0001);
    let reader = persist(&graph, &dir.path().join("restricted.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    let exact = reader.reference().with_path_context(4);
    let unused = unused_connector_overlay(&graph);
    let mut free_graph = graph.clone();
    free_graph.set_resolved_restrictions(Vec::new());
    let free = persist(&free_graph, &dir.path().join("free.mrt"));
    let free = RoutingEngine::from_package(free.package.clone());
    let mut differs = false;
    for origin in grid_points() {
        for penalty in [None, Some(7.5), Some(60.0)] {
            let mut request = reverse(grid_isochrone_request(
                MobilityProfile::Wheeled,
                [20.0, 45.0, 90.0],
            ));
            request.origin = origin;
            request.options.sar = penalty.map(sar_turn_restrictions);
            let context = format!("{origin:?} penalty {penalty:?}");
            let expected = exact.isochrone(request.clone()).unwrap();
            let actual = compact.isochrone(request.clone()).unwrap();
            assert_isochrone_parity(&expected, &actual, &context);
            differs |= free.isochrone(request.clone()).unwrap().buckets != actual.buckets;
            request.options.dynamic_overlay = Some(unused.clone());
            let patched = compact.isochrone(request).unwrap();
            for (actual, patched) in actual.buckets.iter().zip(&patched.buckets) {
                if actual.metric != crate::RouteIsochroneMetric::DistanceM {
                    assert_eq!(actual.edge_ids, patched.edge_ids, "{context} patch");
                }
            }
        }
    }
    assert!(differs, "the restrictions changed no reverse isochrone");
}

/// Whole edges blocked by an overlay (with connectors too dear to use) are
/// blocked edges to the reference.
#[test]
fn reverse_overlay_isochrone_with_irrelevant_patch_matches_reference() {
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
    overlay.virtual_edges.push(edge_connector(
        0,
        crate::RouteDynamicVirtualEdgeKind::CrossCountry,
        (grid_edge(&graph, (2, 3), (2, 4)), 0.35),
        (grid_edge(&graph, (3, 2), (3, 3)), 0.6),
        1e7,
    ));
    // Too long for the distance contour too.
    overlay.virtual_edges[0].distance_m = 1e7;
    overlay.refresh_diagnostics();
    for (profile, limits) in PROFILES {
        let mut blocked_by_id = reverse(grid_isochrone_request(profile, limits));
        blocked_by_id.options.blocked_edge_ids.extend(blocked);
        let expected = oracle.isochrone(blocked_by_id).unwrap();
        let mut request = reverse(grid_isochrone_request(profile, limits));
        request.options.dynamic_overlay = Some(overlay.clone());
        let actual = compact.isochrone(request).unwrap();
        assert_isochrone_parity(&expected, &actual, &format!("{profile:?}"));
        let plain = compact
            .isochrone(reverse(grid_isochrone_request(profile, limits)))
            .unwrap();
        assert_ne!(
            plain.buckets, actual.buckets,
            "{profile:?}: nothing blocked"
        );
    }
}

/// Reverse isochrones on a patch with partial blocks and connectors: every
/// edge reached whole leaves, from just past its start, a route to the
/// origin within the contour; partial blocks only remove reach and no
/// crossing lies in a blocked range; a cheap connector into the origin's
/// edge extends the reach to edges the plain isochrone never reaches.
#[test]
fn reverse_overlay_isochrones_follow_splits_and_connectors() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let overlay = grid_overlay(&graph);
    let blocked = overlay
        .split_edge_ranges
        .iter()
        .map(|split| (split.edge_id, split.blocked_ranges.clone()))
        .collect::<Vec<_>>();
    let far = grid_edge(&graph, (4, 0), (4, 1));
    // From a far corner to just behind the origin (on the origin's edge).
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
            (far, 0.9),
            (edge, 0.2),
            1.0,
        ));
    }
    connected.refresh_diagnostics();
    let mut checked = 0;
    for (profile, limits) in PROFILES {
        let plain = compact
            .isochrone(reverse(grid_isochrone_request(profile, limits)))
            .unwrap();
        let isochrone = |overlay: &crate::RouteDynamicOverlay| {
            let mut request = reverse(grid_isochrone_request(profile, limits));
            request.options.dynamic_overlay = Some(overlay.clone());
            (request.clone(), compact.isochrone(request).unwrap())
        };
        let (request, split) = isochrone(&overlay);
        assert_ne!(
            plain.buckets, split.buckets,
            "{profile:?}: splits changed nothing"
        );
        for (plain, bucket) in plain.buckets.iter().zip(&split.buckets) {
            let context = format!("{profile:?} {:?} {}", bucket.metric, bucket.contour);
            for fragment in &bucket.boundary_fragments {
                let Some((_, ranges)) = blocked.iter().find(|(edge, _)| *edge == fragment.edge_id)
                else {
                    continue;
                };
                let (low, high) = (
                    fragment.start_fraction.min(fragment.end_fraction),
                    fragment.start_fraction.max(fragment.end_fraction),
                );
                for range in ranges {
                    assert!(
                        high <= range.start_fraction + 1e-9 || low >= range.end_fraction - 1e-9,
                        "{context}: crossing {low}..{high} inside blocked {range:?}"
                    );
                }
            }
            if bucket.metric != crate::RouteIsochroneMetric::Cost {
                continue;
            }
            for edge in &bucket.edge_ids {
                if blocked.iter().any(|(split, _)| split == edge) {
                    continue;
                }
                // Overlay connectors may only add reach; split edges aside,
                // the route from just past the edge's start costs at most the
                // contour.
                let start = along_grid_edge(&graph, *edge, 0.02);
                let found = route(&oracle, start, request.origin, profile, |route| {
                    route.options.dynamic_overlay = None;
                    route.options.blocked_edge_ranges = blocked
                        .iter()
                        .flat_map(|(_, ranges)| ranges.iter().copied())
                        .collect();
                });
                let reached_plain = plain.edge_ids.contains(edge);
                if let Some(found) = found {
                    assert!(
                        found.cost <= bucket.contour * (1.0 + 1e-6) + 1e-6 || !reached_plain,
                        "{context}: edge {edge} reached, but the route from it costs {}",
                        found.cost
                    );
                    checked += 1;
                }
            }
        }
        let (_, extended) = isochrone(&connected);
        assert!(
            extended
                .buckets
                .iter()
                .zip(&plain.buckets)
                .any(|(extended, plain)| extended.edge_ids.contains(&far)
                    && !plain.edge_ids.contains(&far)),
            "{profile:?}: the connector did not extend the reverse isochrone"
        );
        for (plain, extended) in plain.buckets.iter().zip(&extended.buckets) {
            for edge in &plain.edge_ids {
                assert!(extended.edge_ids.contains(edge), "{profile:?}: lost {edge}");
            }
        }
    }
    assert!(checked > 10, "only {checked} edges checked by route");
}

/// Destination-only roads: arriving at an origin inside a private ring may
/// use the ring (its pocket is open to a trip that ends there), so the
/// reverse isochrone reaches out of the ring like the relaxed one, and with
/// a second origin outside it matches the reference, on the package and the
/// patch.
#[test]
fn reverse_isochrones_enter_a_destination_only_ring_to_arrive() {
    let dir = tempdir().unwrap();
    let graph = grid_with_private_ring();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let mut unused = unused_connector_overlay(&graph);
    unused.virtual_edges[0].distance_m = 1e7;
    let (inside, outside) = (grid_points()[0], GeoPoint::new(0.0041, 0.0046));
    let profile = MobilityProfile::Wheeled;
    let limits = [20.0, 45.0, 90.0];
    let mut request = reverse(grid_isochrone_request(profile, limits));
    request.origin = inside;
    let strict = compact.isochrone(request.clone()).unwrap();
    let widest = |result: &crate::RouteIsochroneResult| {
        result
            .buckets
            .iter()
            .map(|bucket| bucket.edge_ids.len())
            .max()
            .unwrap()
    };
    assert!(
        widest(&strict) >= 64,
        "the arrival stays trapped in its ring"
    );
    assert_isochrone_parity(
        &oracle.isochrone(request.clone()).unwrap(),
        &strict,
        "inside",
    );
    request.origins = vec![crate::RouteIsochroneOrigin::new(outside)];
    for order in [RouteIsochroneOrder::Cost, RouteIsochroneOrder::Time] {
        request.order = order;
        let both = compact.isochrone(request.clone()).unwrap();
        let expected = oracle.isochrone(request.clone()).unwrap();
        assert_isochrone_parity(&expected, &both, &format!("both {order:?}"));
        let mut patched = request.clone();
        patched.options.dynamic_overlay = Some(unused.clone());
        let patched = compact.isochrone(patched).unwrap();
        assert_isochrone_parity(&expected, &patched, &format!("both {order:?} patch"));
    }
}
