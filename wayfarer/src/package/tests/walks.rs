//! Walks through clean pieces (`search::Run::walk_forward`)

use super::sar_stage0::{randomly_restricted_grid, sar_turn_restrictions};
use super::search_core_fixes::small_graph;
use super::*;

/// Four junctions round a middle junction, the south side a chain of four
/// nodes with dead-end trees hanging off it (a branching one at its second
/// node, a single edge at its third), and dead ends off two junctions. The
/// chain is one-way eastbound with `one_way`; `barriers` are OSM node ids
/// with a gate.
const PIECE_NODES: [(i64, (f64, f64)); 17] = [
    (1, (0.0, 0.0)),
    (11, (0.00002, 0.002)),
    (12, (0.0, 0.004)),
    (13, (0.00003, 0.006)),
    (14, (0.00001, 0.008)),
    (2, (0.0, 0.010)),
    (3, (0.004, 0.0)),
    (31, (0.0042, 0.005)),
    (4, (0.004, 0.010)),
    (5, (0.002, 0.005)),
    (21, (-0.001, 0.004)),
    (22, (-0.002, 0.0041)),
    (23, (-0.0015, 0.0049)),
    (24, (-0.0008, 0.006)),
    (25, (-0.001, 0.0101)),
    (26, (-0.0005, -0.0015)),
    (27, (-0.0012, -0.0016)),
];

/// The position of [`piece_graph`]'s OSM node `id`.
fn piece_node(id: i64) -> (f64, f64) {
    PIECE_NODES.iter().find(|(node, _)| *node == id).unwrap().1
}

pub(super) fn piece_graph(one_way: bool, barriers: &[i64]) -> RoadGraph {
    piece_graph_with(one_way, barriers, &[])
}

/// [`piece_graph`] with `extra` ways between its OSM nodes (residential,
/// both ways; ids from 121).
pub(super) fn piece_graph_with(one_way: bool, barriers: &[i64], extra: &[(i64, i64)]) -> RoadGraph {
    let at = piece_node;
    let chain = [(1, 11), (11, 12), (12, 13), (13, 14), (14, 2)];
    let others = [
        (1, 3),
        (2, 4),
        (3, 31),
        (31, 4),
        (1, 5),
        (2, 5),
        (3, 5),
        (4, 5),
        (12, 21),
        (21, 22),
        (21, 23),
        (13, 24),
        (2, 25),
        (1, 26),
        (26, 27),
    ];
    let mut builder = RoadGraphBuilder::new("pieces");
    for (index, (a, b)) in chain.iter().chain(&others).chain(extra).enumerate() {
        let access = if one_way && index < chain.len() {
            DirectionalAccess::Forward
        } else {
            DirectionalAccess::Both
        };
        builder.push_way(way(
            101 + index as i64,
            at(*a),
            at(*b),
            *a,
            *b,
            RoadType::Residential,
            access,
        ));
    }
    builder.set_barrier_node_tags(
        barriers
            .iter()
            .map(|node| {
                (
                    *node,
                    wayfarer_road_graph::NodeBarrierTags {
                        barrier: "gate".to_string(),
                        ..Default::default()
                    },
                )
            })
            .collect(),
    );
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

/// Points on every way of [`piece_graph`] and off its corners.
pub(super) fn piece_points() -> Vec<GeoPoint> {
    vec![
        GeoPoint::new(0.00001, 0.001),
        GeoPoint::new(0.00001, 0.005),
        GeoPoint::new(0.00002, 0.009),
        GeoPoint::new(0.002, 0.0),
        GeoPoint::new(0.002, 0.010),
        GeoPoint::new(0.0041, 0.0025),
        GeoPoint::new(0.001, 0.0025),
        GeoPoint::new(0.003, 0.0075),
        GeoPoint::new(-0.0015, 0.00405),
        GeoPoint::new(-0.0012, 0.0045),
        GeoPoint::new(-0.0004, 0.006),
        GeoPoint::new(-0.0005, 0.0101),
        GeoPoint::new(-0.0009, -0.00155),
    ]
}

/// Routes every ordered pair of `points` with walks and without, and against
/// the reference: the same costs and paths, durations within rounding.
/// Returns the routes found and the edges walked.
pub(super) fn assert_walks_match_per_edge(
    reader: &Fixture,
    points: &[GeoPoint],
    configure: impl Fn(&mut LegRequest),
) -> (usize, usize) {
    assert_profile_walks_match_per_edge(
        reader,
        points,
        &[MobilityProfile::Wheeled, MobilityProfile::OnFoot],
        configure,
    )
}

/// [`assert_walks_match_per_edge`] for `profiles`.
pub(super) fn assert_profile_walks_match_per_edge(
    reader: &Fixture,
    points: &[GeoPoint],
    profiles: &[MobilityProfile],
    configure: impl Fn(&mut LegRequest),
) -> (usize, usize) {
    let (oracle, compact) = engines(reader);
    let mut found = 0;
    search::walks::take_walked();
    for profile in profiles.iter().copied() {
        for origin in points {
            for destination in points {
                if origin == destination {
                    continue;
                }
                let case = format!("{profile:?} {origin:?} -> {destination:?}");
                let walked = route(&compact, *origin, *destination, profile, &configure);
                search::walks::set_off(true);
                let per_edge = route(&compact, *origin, *destination, profile, &configure);
                search::walks::set_off(false);
                let reference = route(&oracle, *origin, *destination, profile, &configure);
                assert_eq!(walked.is_some(), per_edge.is_some(), "{case}");
                assert_eq!(walked.is_some(), reference.is_some(), "{case}");
                let (Some(walked), Some(per_edge), Some(reference)) = (walked, per_edge, reference)
                else {
                    continue;
                };
                found += 1;
                assert_eq!(walked.edge_ids, per_edge.edge_ids, "{case}");
                // The walks move where the two halves meet; a path's sums
                // are taken in path order, so they keep every bit.
                assert_eq!(
                    [walked.cost, walked.duration_s, walked.distance_m].map(f64::to_bits),
                    [per_edge.cost, per_edge.duration_s, per_edge.distance_m].map(f64::to_bits),
                    "{case}: walks {} vs per edge {}",
                    walked.cost,
                    per_edge.cost
                );
                assert!(
                    (walked.cost - reference.cost).abs() <= 1e-3 * reference.cost.max(1.0),
                    "{case}: walks {} vs reference {}",
                    walked.cost,
                    reference.cost
                );
            }
        }
    }
    (found, search::walks::take_walked())
}

#[test]
fn walks_through_pieces_match_the_per_edge_search() {
    let dir = tempdir().unwrap();
    let reader = persist(&piece_graph(false, &[]), &dir.path().join("pieces.mrt"));
    // Endpoints inside pieces (on the chain, in each dead-end tree) and
    // outside; the two sides meet across the chain from corner to corner.
    let (found, walked) = assert_walks_match_per_edge(&reader, &piece_points(), |_| {});
    assert!(found > 250, "{found} routes");
    assert!(walked > 100, "{walked} edges walked");
}

#[test]
fn walks_match_the_per_edge_search_on_a_one_way_chain() {
    let dir = tempdir().unwrap();
    let reader = persist(&piece_graph(true, &[]), &dir.path().join("one-way.mrt"));
    let (found, walked) = assert_walks_match_per_edge(&reader, &piece_points(), |_| {});
    assert!(found > 250 && walked > 0, "{found} routes, {walked} walked");
}

#[test]
fn walks_match_the_per_edge_search_with_gates_inside_pieces() {
    let dir = tempdir().unwrap();
    // A gate on the chain (13) and one in a dead-end tree (21): each costs
    // more than a U-turn for vehicles, less for walkers.
    let reader = persist(
        &piece_graph(false, &[13, 21]),
        &dir.path().join("gates.mrt"),
    );
    let (found, walked) = assert_walks_match_per_edge(&reader, &piece_points(), |_| {});
    assert!(found > 250 && walked > 0, "{found} routes, {walked} walked");
}

#[test]
fn walks_match_the_per_edge_search_around_restrictions() {
    let dir = tempdir().unwrap();
    let mut graph = piece_graph(false, &[]);
    let edge = |way: i64, from: i64, to: i64| edge_between(&graph, way, from, to);
    let restriction = |relation_id: i64, from_edge_id: u64, to_edge_id: u64, via_node_id: i64| {
        ResolvedEdgeRestriction::Simple {
            relation_id,
            restriction: "no_left_turn".into(),
            from_edge_id,
            to_edge_id,
            via_node_id,
            osm_mode_mask: OsmMode::MOTOR_VEHICLE,
            mobility_mode_mask: MobilityMode::WHEELED,
        }
    };
    // Via chain node 12: its piece (the chain and its trees) keeps the
    // per-edge search. At junction 2, eastbound traffic off the chain may
    // not turn north towards 4 or 5: it turns round in the dead end at 25
    // (way 118), or further on.
    let restrictions = vec![
        restriction(1, edge(102, 11, 12), edge(103, 12, 13), 12),
        restriction(2, edge(105, 14, 2), edge(107, 2, 4), 2),
        restriction(3, edge(105, 14, 2), edge(111, 2, 5), 2),
    ];
    let dead_end = [edge(118, 2, 25), edge(118, 25, 2)];
    graph.set_resolved_restrictions(restrictions);
    let reader = persist(&graph, &dir.path().join("restrictions.mrt"));
    let (found, _) = assert_walks_match_per_edge(&reader, &piece_points(), |_| {});
    assert!(found > 250, "{found} routes");
    // The dead end's turn: from the chain north towards 4.
    let (_, compact) = engines(&reader);
    let turn = route(
        &compact,
        GeoPoint::new(0.00001, 0.005),
        GeoPoint::new(0.002, 0.010),
        MobilityProfile::Wheeled,
        |_| {},
    )
    .expect("route");
    assert!(
        turn.edge_ids.windows(2).any(|pair| pair == dead_end),
        "{:?}",
        turn.edge_ids
    );
}

#[test]
fn walks_match_the_per_edge_search_with_blocked_edges() {
    let dir = tempdir().unwrap();
    let graph = piece_graph(false, &[]);
    // A blocked chain edge and a blocked tree edge: the chain becomes two
    // dead ends.
    let blocked = [
        edge_between(&graph, 103, 12, 13),
        edge_between(&graph, 115, 21, 22),
    ];
    let reader = persist(&graph, &dir.path().join("blocked.mrt"));
    let (found, walked) = assert_walks_match_per_edge(&reader, &piece_points(), |request| {
        request.options.blocked_edge_ids.extend(blocked);
    });
    assert!(found > 200 && walked > 0, "{found} routes, {walked} walked");
}

/// Matrix cells keep every bit whichever mode searched them: a pairwise cell
/// joins two search halves, a row sums one forward search's labels, and both
/// report a path's sums in path order. Points inside pieces (where the
/// pairwise search walks), around junctions and restrictions, walkers and
/// drivers.
#[test]
fn matrix_modes_agree_to_the_bit() {
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    // SAR turn penalties on random restrictions: both halves charge them.
    let graphs = [
        (
            "pieces",
            piece_graph(false, &[13, 21]),
            piece_points(),
            None,
        ),
        ("grid", grid_with_private_block(), grid_points(), None),
        (
            "restricted",
            randomly_restricted_grid(7),
            grid_points(),
            Some(45.0),
        ),
    ];
    for (name, graph, points, penalty) in graphs {
        let reader = persist(&graph, &dir.path().join(format!("{name}.mrt")));
        let (_, compact) = engines(&reader);
        // SAR serves vehicles only.
        let profiles = match penalty {
            Some(_) => &[MobilityProfile::Wheeled][..],
            None => &[MobilityProfile::Wheeled, MobilityProfile::OnFoot],
        };
        for profile in profiles.iter().copied() {
            let modes = [MatrixMode::Pairwise, MatrixMode::Rows, MatrixMode::Columns];
            let [pairwise, rows, columns] = modes.map(|mode| {
                let mut request =
                    crate::RouteMatrixRequest::new(points.clone(), points.clone(), profile);
                request.options.max_correlation_distance_m = 60;
                request.options.sar = penalty.map(sar_turn_restrictions);
                test_mode::set(Some(mode));
                let result = compact.matrix(request);
                test_mode::set(None);
                result
            });
            let mut reachable = 0;
            for ((p, r), c) in pairwise.cells.iter().zip(&rows.cells).zip(&columns.cells) {
                let cell = format!(
                    "{name} {profile:?} {} -> {}",
                    p.source_index, p.target_index
                );
                assert_eq!(p.status, r.status, "{cell}");
                assert_eq!(p.status, c.status, "{cell} backward");
                assert_eq!(p.edge_ids, r.edge_ids, "{cell}");
                assert_eq!(p.edge_ids, c.edge_ids, "{cell} backward");
                let bits = |cell: &crate::RouteMatrixCell| {
                    [cell.cost, cell.duration_s, cell.distance_m]
                        .map(|value| value.map(f64::to_bits))
                };
                assert_eq!(bits(p), bits(r), "{cell}: {:?} vs {:?}", p.cost, r.cost);
                assert_eq!(
                    bits(r),
                    bits(c),
                    "{cell} backward: {:?} vs {:?}",
                    r.cost,
                    c.cost
                );
                reachable += usize::from(p.cost.is_some());
            }
            assert!(
                reachable >= points.len() * 2,
                "{name} {profile:?}: {reachable} cells"
            );
        }
    }
}

/// The incoming adjacency, sources and end headings derive from edge twins.
/// A node's in-edges are the twins of its out-edges and its edges without a
/// twin, in ascending edge order, each with its source; an edge's end heading is its twin's start reversed, or
/// stored for an edge without a twin.
#[test]
fn twins_derive_in_edges_sources_and_end_headings() {
    let dir = tempdir().unwrap();
    // A one-way motorway has one directed edge (no mode may go against it,
    // nor is it drivable that way), without a twin.
    let (both, residential) = (DirectionalAccess::Both, RoadType::Residential);
    let motorway = |id, a, b, node_a, node_b| RoutableWay {
        highway: Some("motorway".into()),
        ..way(
            id,
            a,
            b,
            node_a,
            node_b,
            RoadType::Motorway,
            DirectionalAccess::Forward,
        )
    };
    let graph = small_graph(
        "twins",
        vec![
            motorway(1, (0.0, 0.0), (0.0, 0.002), 10, 11),
            way(2, (0.0, 0.002), (0.002, 0.002), 11, 12, residential, both),
            way(3, (0.002, 0.002), (0.002, 0.0), 12, 13, residential, both),
            motorway(4, (0.0, 0.0), (0.002, 0.0), 10, 13),
            motorway(6, (0.002, 0.0), (0.0, 0.0), 13, 10),
            way(5, (0.002, 0.0), (0.0, 0.002), 13, 11, residential, both),
        ],
    );
    let reader = persist(&graph, &dir.path().join("twins.mrt"));
    let view = reader.package.view();
    use wayfarer_package::format::{NO_HEADING, NO_TWIN};
    let lone = view
        .edge_twin
        .iter()
        .filter(|twin| **twin == NO_TWIN)
        .count();
    assert!(
        lone > 0 && lone < view.edge_count,
        "{lone} edges without a twin"
    );
    assert_eq!(view.lone_in_edge.len(), lone);
    let source_of = |edge: u32| {
        (0..view.node_count as u32)
            .find(|node| {
                (view.first_out[*node as usize]..view.first_out[*node as usize + 1]).contains(&edge)
            })
            .unwrap()
    };
    for node in 0..view.node_count {
        let expected = (0..view.edge_count as u32)
            .filter(|edge| view.edge_target[*edge as usize] as usize == node)
            .map(|edge| (edge, source_of(edge)))
            .collect::<Vec<_>>();
        assert_eq!(
            view.in_edges(node).collect::<Vec<_>>(),
            expected,
            "node {node}"
        );
    }
    // Sources: the twin's target, or by the out-adjacency.
    for edge in 0..view.edge_count {
        assert_eq!(
            view.edge_source(edge),
            source_of(edge as u32),
            "edge {edge}"
        );
    }
    // End headings: the twin's start heading reversed, or stored.
    let end_heading = graph
        .graph
        .edge_references()
        .map(|edge| (edge.weight().edge_id, edge.weight().end_heading_deg))
        .collect::<std::collections::HashMap<_, _>>();
    for edge in 0..view.edge_count {
        let expected = end_heading[&view.edge_id(edge)].unwrap_or(NO_HEADING);
        assert_eq!(view.heading_end(edge), expected, "edge {edge}");
    }
}

#[test]
fn piece_kinds_mark_the_chain_and_its_trees() {
    let dir = tempdir().unwrap();
    let reader = persist(&piece_graph(false, &[13]), &dir.path().join("kinds.mrt"));
    let view = reader.package.view();
    let column = reader
        .package
        .file()
        .column_for(MobilityProfile::Wheeled)
        .unwrap();
    let kinds = view.piece_kinds.column(column).expect("piece kinds");
    let node = |osm: i64| {
        let (lat, lng) = piece_node(osm);
        // The package stores the vector in fixed point, so compare its
        // round trip.
        use wayfarer_package::format::{fixed_xyz, unit_xyz, xyz_from_fixed};
        let xyz = xyz_from_fixed(fixed_xyz(unit_xyz(lat, lng)));
        (0..view.node_count as u32)
            .find(|node| view.xyz(*node) == xyz)
            .unwrap()
    };
    use wayfarer_package::format::PieceKind;
    for (osm, kind) in [
        (1, PieceKind::Other),
        (2, PieceKind::Other),
        (5, PieceKind::Other),
        (31, PieceKind::Chain),
        (11, PieceKind::Chain),
        (12, PieceKind::Chain),
        (13, PieceKind::Chain),
        (14, PieceKind::Chain),
        (21, PieceKind::Tree),
        (22, PieceKind::Tree),
        (24, PieceKind::Tree),
        (25, PieceKind::Tree),
        (27, PieceKind::Tree),
    ] {
        assert_eq!(kinds.kind(node(osm)), kind, "node {osm}");
    }
}

/// A chain from junction 1 east along a primary road to 2, where it turns
/// back west-north-west onto a residential road (a hairpin dearer than a
/// U-turn) towards junction 3, with a 7 m dead end straight on at 2.
/// Junctions 1 and 3 also meet through 4 and 5, far to the west.
pub(super) fn hairpin_graph() -> RoadGraph {
    let at = |id: i64| match id {
        1 => (0.0, 0.0),
        2 => (0.0, 0.004),
        3 => (0.0008, 0.0002),
        6 => (0.0, 0.00406),
        4 => (0.0004, -0.006),
        5 => (0.0006, -0.008),
        _ => unreachable!(),
    };
    let ways = [
        (1, 2, RoadType::Primary),
        (2, 3, RoadType::Residential),
        (2, 6, RoadType::Residential),
        (1, 4, RoadType::Residential),
        (4, 3, RoadType::Residential),
        (1, 5, RoadType::Residential),
        (5, 3, RoadType::Residential),
    ];
    let mut builder = RoadGraphBuilder::new("hairpin");
    for (index, (a, b, road_type)) in ways.iter().enumerate() {
        builder.push_way(way(
            201 + index as i64,
            at(*a),
            at(*b),
            *a,
            *b,
            *road_type,
            DirectionalAccess::Both,
        ));
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

#[test]
fn walks_stop_at_a_turn_dearer_than_a_u_turn() {
    let dir = tempdir().unwrap();
    let graph = hairpin_graph();
    let excursion = [
        edge_between(&graph, 201, 1, 2),
        edge_between(&graph, 203, 2, 6),
        edge_between(&graph, 203, 6, 2),
        edge_between(&graph, 202, 2, 3),
    ];
    let reader = persist(&graph, &dir.path().join("hairpin.mrt"));
    let points = [
        GeoPoint::new(0.0001, -0.0015),
        GeoPoint::new(0.0007, -0.0015),
        GeoPoint::new(0.0005, -0.007),
    ];
    let (found, walked) = assert_walks_match_per_edge(&reader, &points, |_| {});
    assert!(found >= 6 && walked > 0, "{found} routes, {walked} walked");
    // From the south-west road to the north-west one, cars turn round in the
    // dead end rather than take the hairpin.
    let (_, compact) = engines(&reader);
    let route = route(
        &compact,
        points[0],
        points[1],
        MobilityProfile::Wheeled,
        |_| {},
    )
    .expect("route");
    assert!(
        route.edge_ids.windows(4).any(|window| window == excursion),
        "{:?}",
        route.edge_ids
    );
}
