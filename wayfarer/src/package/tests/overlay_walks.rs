//! Walks in overlay searches (`search::patch::walk`)

use super::overlays::edge_connector;
use super::walks::{assert_walks_match_per_edge, hairpin_graph, piece_graph, piece_points};
use super::*;

/// A point on [`piece_graph`]'s way `.0` from OSM node `.1` to `.2`, at
/// fraction `.3`.
type PiecePoint = (i64, i64, i64, f64);

/// Partial blocks of `ranges` (way, from, to, start, end) on
/// [`piece_graph`], with `connectors` ((way, from, to, fraction) at both
/// ends, cost) added.
fn piece_overlay(
    graph: &RoadGraph,
    ranges: &[(i64, i64, i64, f64, f64)],
    connectors: &[(PiecePoint, PiecePoint, f64)],
) -> crate::RouteDynamicOverlay {
    let edge = |(way, from, to): (i64, i64, i64)| edge_between(graph, way, from, to);
    let mut overlay = crate::RouteDynamicOverlay::from_blocked_ranges(
        &ranges
            .iter()
            .map(|(way, from, to, start, end)| crate::RouteEdgeRange {
                edge_id: edge((*way, *from, *to)),
                start_fraction: *start,
                end_fraction: *end,
            })
            .collect::<Vec<_>>(),
    );
    for (index, (source, target, cost)) in connectors.iter().enumerate() {
        overlay.virtual_edges.push(edge_connector(
            index as u64,
            crate::RouteDynamicVirtualEdgeKind::RoadToRoadBypass,
            (edge((source.0, source.1, source.2)), source.3),
            (edge((target.0, target.1, target.2)), target.3),
            *cost,
        ));
    }
    overlay.refresh_diagnostics();
    overlay
}

/// Routes every pair of [`piece_points`] over `overlay` with walks, without
/// and against the reference.
fn assert_overlay_walks_match(
    name: &str,
    barriers: &[i64],
    overlay: crate::RouteDynamicOverlay,
) -> (usize, usize) {
    let dir = tempdir().unwrap();
    let graph = piece_graph(false, barriers);
    let reader = persist(&graph, &dir.path().join(format!("{name}.mrt")));
    assert_walks_match_per_edge(&reader, &piece_points(), |request| {
        request.options.dynamic_overlay = Some(overlay.clone());
    })
}

#[test]
fn overlay_walks_match_with_a_split_edge_on_a_chain() {
    let graph = piece_graph(false, &[]);
    // The chain edge 12 -> 13 partly blocked with a bypass round the gap,
    // and 13 -> 12 blocked from the middle to its end.
    let overlay = piece_overlay(
        &graph,
        &[(103, 12, 13, 0.3, 0.6), (103, 13, 12, 0.5, 1.0)],
        &[((103, 12, 13, 0.3), (103, 12, 13, 0.6), 30.0)],
    );
    let (found, walked) = assert_overlay_walks_match("chain-split", &[], overlay);
    assert!(found > 250 && walked > 0, "{found} routes, {walked} walked");
}

#[test]
fn overlay_walks_match_with_a_split_edge_in_a_dead_end() {
    let graph = piece_graph(false, &[]);
    // The far half of the dead end 21 -> 22 blocked (a dead end inside the
    // tree's edge), and the dead end off junction 2 cut in its middle.
    let overlay = piece_overlay(
        &graph,
        &[
            (115, 21, 22, 0.5, 1.0),
            (118, 2, 25, 0.4, 0.6),
            (118, 25, 2, 0.4, 0.6),
        ],
        &[],
    );
    let (found, walked) = assert_overlay_walks_match("tree-split", &[], overlay);
    assert!(found > 200 && walked > 0, "{found} routes, {walked} walked");
}

#[test]
fn overlay_walks_match_with_connectors_inside_pieces_and_at_junctions() {
    let graph = piece_graph(false, &[]);
    // From inside the chain's tree at 24 to junction 4 (fraction 1 of
    // 31 -> 4), and from junction 1 (fraction 0 of 1 -> 26) into the dead
    // end 21 -> 23.
    let overlay = piece_overlay(
        &graph,
        &[],
        &[
            ((117, 13, 24, 0.5), (109, 31, 4, 1.0), 40.0),
            ((119, 1, 26, 0.0), (116, 21, 23, 0.5), 20.0),
        ],
    );
    let (found, walked) = assert_overlay_walks_match("connectors", &[], overlay);
    assert!(found > 250 && walked > 0, "{found} routes, {walked} walked");
}

#[test]
fn overlay_walks_match_where_the_best_path_takes_a_connector_across_pieces() {
    let graph = piece_graph(false, &[]);
    // A cheap connector from the dead end off junction 2 (at 25) to the one
    // off junction 1 (at 26), across the untouched chain between them:
    // routes between the roads north of 2 and of 1 take it, and the
    // searches walk the chain on the way.
    let overlay = piece_overlay(&graph, &[], &[((118, 2, 25, 0.5), (119, 1, 26, 0.5), 2.0)]);
    let (found, walked) = assert_overlay_walks_match("shortcut", &[], overlay.clone());
    assert!(found > 250 && walked > 0, "{found} routes, {walked} walked");
    // With gates on the chain (13) and in its tree (21): turning back at a
    // gate costs more than a U-turn for vehicles.
    let (found, walked) = assert_overlay_walks_match("shortcut-gates", &[13, 21], overlay.clone());
    assert!(found > 250 && walked > 0, "{found} routes, {walked} walked");
    let dir = tempdir().unwrap();
    let reader = persist(&graph, &dir.path().join("shortcut-route.mrt"));
    let (_, compact) = engines(&reader);
    let taken = route(
        &compact,
        GeoPoint::new(0.002, 0.010),
        GeoPoint::new(0.002, 0.0),
        MobilityProfile::Wheeled,
        |request| request.options.dynamic_overlay = Some(overlay.clone()),
    )
    .expect("route");
    assert!(
        taken.edge_ids.iter().any(|id| id >> 63 == 1),
        "{:?}",
        taken.edge_ids
    );
}

#[test]
fn overlay_walks_stop_at_a_turn_dearer_than_a_u_turn() {
    let dir = tempdir().unwrap();
    let graph = hairpin_graph();
    let excursion = [
        edge_between(&graph, 201, 1, 2),
        edge_between(&graph, 203, 2, 6),
        edge_between(&graph, 203, 6, 2),
        edge_between(&graph, 202, 2, 3),
    ];
    // A dear connector between the two western roads touches their pieces,
    // not the chain from 1 through 2 to 3.
    let edge = |way: i64, from: i64, to: i64| edge_between(&graph, way, from, to);
    let mut overlay = crate::RouteDynamicOverlay::default();
    overlay.virtual_edges.push(edge_connector(
        0,
        crate::RouteDynamicVirtualEdgeKind::CrossCountry,
        (edge(204, 1, 4), 0.5),
        (edge(206, 1, 5), 0.5),
        1e5,
    ));
    overlay.refresh_diagnostics();
    let reader = persist(&graph, &dir.path().join("hairpin-overlay.mrt"));
    let points = [
        GeoPoint::new(0.0001, -0.0015),
        GeoPoint::new(0.0007, -0.0015),
        GeoPoint::new(0.0005, -0.007),
    ];
    let configure = |request: &mut LegRequest| {
        request.options.dynamic_overlay = Some(overlay.clone());
    };
    let (found, walked) = assert_walks_match_per_edge(&reader, &points, configure);
    assert!(found >= 6 && walked > 0, "{found} routes, {walked} walked");
    let (_, compact) = engines(&reader);
    let route = route(
        &compact,
        points[0],
        points[1],
        MobilityProfile::Wheeled,
        configure,
    )
    .expect("route");
    assert!(
        route.edge_ids.windows(4).any(|window| window == excursion),
        "{:?}",
        route.edge_ids
    );
}
