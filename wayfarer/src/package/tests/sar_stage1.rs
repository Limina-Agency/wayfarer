//! SAR stage 1: the physical graph (R1 `legal_access`, R2 `wrong_way`) and
//! barrier nodes (R4 `barriers`).

use super::derived_columns::costing_grid_graph;
use super::sar_stage2::{sar_path_grid_graph, sar_stage2_sets};
use super::search_core_fixes::assert_consistent;
use super::*;

/// Grid node `(row, col)`'s OSM id in [`sar_grid_graph`].
fn sar_grid_node(row: usize, col: usize) -> i64 {
    2_000 + (row * 10 + col) as i64
}

/// A 5x5 grid whose row 0 is one way through every node (so a barrier on it
/// sits where that way passes through), with ways the law closes to
/// vehicles, one-ways walkers use both ways, and barrier nodes. Without
/// `sar_ways` the ways closed to every mode are left out.
fn sar_grid_graph(sar_ways: bool) -> RoadGraph {
    use wayfarer_road_graph::NodeBarrierTags;
    let (lat, lng) = (GRID_LAT, GRID_LNG);
    let node = sar_grid_node;
    let mut builder = RoadGraphBuilder::new("sar-grid");
    let mut barriers = std::collections::HashMap::new();
    let barrier = |value: &str, access: Option<&str>| NodeBarrierTags {
        barrier: value.into(),
        access: access.map(Into::into),
        ..Default::default()
    };
    barriers.insert(node(0, 2), barrier("gate", None));
    barriers.insert(node(2, 3), barrier("gate", Some("no")));
    barriers.insert(node(4, 3), barrier("bollard", None));
    barriers.insert(node(1, 0), barrier("wicket_gate", None));
    builder.set_barrier_node_tags(barriers);
    // Row 0: one way through all five nodes.
    builder.push_way(RoutableWay {
        osm_way_id: 100,
        points: (0..5).map(|col| (lat[0], lng[col])).collect(),
        source_node_ids: (0..5).map(|col| Some(node(0, col))).collect(),
        road_type: RoadType::Residential,
        highway: Some("residential".into()),
        ..Default::default()
    });
    let mut way_id = 200;
    for row in 0..5 {
        for col in 0..5 {
            let mut ways = Vec::new();
            if col + 1 < 5 && row > 0 {
                let mut horizontal = way(
                    way_id,
                    (lat[row], lng[col]),
                    (lat[row], lng[col + 1]),
                    node(row, col),
                    node(row, col + 1),
                    if row == 2 {
                        RoadType::Primary
                    } else {
                        RoadType::Residential
                    },
                    DirectionalAccess::Both,
                );
                match (row, col) {
                    (1, 1) => {
                        horizontal.highway = Some("service".into());
                        horizontal.access = Some("no".into());
                        horizontal.access_restricted = true;
                    }
                    (4, 1) => {
                        horizontal.access = Some("military".into());
                        horizontal.access_restricted = true;
                    }
                    (3, 2) => {
                        horizontal.highway = Some("track".into());
                        horizontal.road_type = RoadType::Track;
                        horizontal.motor_vehicle = Some("forestry".into());
                    }
                    (3, 1) => horizontal.directional_access = DirectionalAccess::Forward,
                    (1, 3) => horizontal.directional_access = DirectionalAccess::Backward,
                    _ => {}
                }
                ways.push(horizontal);
                way_id += 1;
            }
            if row + 1 < 5 {
                let mut vertical = way(
                    way_id,
                    (lat[row], lng[col]),
                    (lat[row + 1], lng[col]),
                    node(row, col),
                    node(row + 1, col),
                    if col == 3 && row == 1 {
                        RoadType::Path
                    } else if col == 2 {
                        RoadType::Secondary
                    } else {
                        RoadType::Residential
                    },
                    DirectionalAccess::Both,
                );
                if (row, col) == (2, 4) {
                    vertical.access = Some("agricultural".into());
                    vertical.access_restricted = true;
                }
                ways.push(vertical);
                way_id += 1;
            }
            for way in ways {
                let closed_to_all = matches!(
                    way.access.as_deref(),
                    Some("no" | "military" | "agricultural")
                );
                if sar_ways || !closed_to_all {
                    builder.push_way(way);
                }
            }
        }
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

fn sar_grid_points() -> Vec<GeoPoint> {
    let (lat, lng) = (GRID_LAT, GRID_LNG);
    let mid = |a: f64, b: f64| (a + b) / 2.0;
    vec![
        GeoPoint::new(0.00005, mid(lng[0], lng[1])),
        GeoPoint::new(0.00005, mid(lng[3], lng[4])),
        GeoPoint::new(lat[4] - 0.00003, mid(lng[3], lng[4])),
        GeoPoint::new(mid(lat[2], lat[3]), lng[4] + 0.00003),
        GeoPoint::new(lat[2] + 0.00003, mid(lng[0], lng[1])),
        GeoPoint::new(mid(lat[3], lat[4]), lng[0] + 0.00003),
        // On the closed road, the military road and the forestry track.
        GeoPoint::new(lat[1] + 0.00002, mid(lng[1], lng[2])),
        GeoPoint::new(lat[4] - 0.00002, mid(lng[1], lng[2])),
        GeoPoint::new(lat[3] + 0.00002, mid(lng[2], lng[3])),
        // Both ends of the one-way at (3, 1).
        GeoPoint::new(lat[3] + 0.00002, lng[1] + 0.0002),
        GeoPoint::new(lat[3] + 0.00002, lng[2] - 0.0002),
    ]
}

pub(super) fn sar_option(json: &str) -> crate::RouteSarOptions {
    serde_json::from_str(json).unwrap()
}

/// The SAR option sets the stage 1 tests run.
fn sar_stage1_sets() -> Vec<(&'static str, crate::RouteSarOptions)> {
    [
        ("r1", r#"{"relaxations":{"legal_access":{}}}"#),
        (
            "r1-military-x2",
            r#"{"relaxations":{"legal_access":{"values":["private","no","customers","military","forestry","agricultural"],"factor":2.0}}}"#,
        ),
        ("r2", r#"{"relaxations":{"wrong_way":{}}}"#),
        (
            "r2-x3-no-entry",
            r#"{"relaxations":{"wrong_way":{"factor":3.0,"entry_s":0}}}"#,
        ),
        ("r4", r#"{"relaxations":{"barriers":{}}}"#),
        (
            "r1-r2-r4",
            r#"{"relaxations":{"legal_access":{},"wrong_way":{},"barriers":{"gate_s":20,"locked_gate_s":45}}}"#,
        ),
        (
            "r1-r2-r3-r4",
            r#"{"relaxations":{"legal_access":{},"wrong_way":{},"turn_restrictions":{},"barriers":{}}}"#,
        ),
    ]
    .into_iter()
    .map(|(name, json)| (name, sar_option(json)))
    .collect()
}

/// R1, R2 and R4 against the reference oracle: routes (bidirectional and
/// forward only), matrices in every mode and isochrones have its costs.
#[test]
fn sar_physical_relaxations_match_the_reference() {
    use super::search::patch::dijkstra;
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let reader = persist(&sar_grid_graph(true), &dir.path().join("sar1.mrt"));
    let (oracle, compact) = engines(&reader);
    let points = sar_grid_points();
    let mut compared = 0;
    let mut used = std::collections::BTreeMap::<crate::SarRelaxationKind, usize>::new();
    for (name, sar) in sar_stage1_sets() {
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
                    for used_relaxation in &report.uses {
                        assert!(
                            report.enabled.contains(&used_relaxation.kind),
                            "{context}: {used_relaxation:?}"
                        );
                        *used.entry(used_relaxation.kind).or_default() += 1;
                    }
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
        for origin in points.iter().take(6) {
            let mut request = grid_isochrone_request(MobilityProfile::Wheeled, [20.0, 45.0, 90.0]);
            request.origin = *origin;
            request.options.sar = Some(sar.clone());
            let reference = oracle.isochrone(request.clone()).unwrap();
            let actual = compact.isochrone(request).unwrap();
            assert_isochrone_parity(&reference, &actual, &format!("{name} {origin:?}"));
        }
    }
    eprintln!("SAR stage 1 parity: {compared} routes, uses {used:?}");
    for kind in [
        crate::SarRelaxationKind::LegalAccess,
        crate::SarRelaxationKind::WrongWay,
        crate::SarRelaxationKind::Barriers,
    ] {
        assert!(
            used.get(&kind).copied().unwrap_or(0) > 5,
            "{kind}: {used:?}"
        );
    }
}

/// Exact node-level distances over `costs` to `targets` (`reversed`: from
/// them), without turn costs: what a potential may not exceed.
fn exact_node_distances(
    g: &SearchGraph<'_>,
    costs: &[f32],
    targets: &[u32],
    reversed: bool,
) -> Vec<f64> {
    use std::cmp::Reverse;
    struct Key(f64);
    impl PartialEq for Key {
        fn eq(&self, other: &Self) -> bool {
            self.cmp(other).is_eq()
        }
    }
    impl Eq for Key {}
    impl PartialOrd for Key {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Key {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            self.0.total_cmp(&other.0)
        }
    }
    let mut dist = vec![f64::INFINITY; g.node_count];
    let mut heap = std::collections::BinaryHeap::new();
    for target in targets {
        dist[*target as usize] = 0.0;
        heap.push(Reverse((Key(0.0), *target)));
    }
    while let Some(Reverse((Key(d), node))) = heap.pop() {
        if d > dist[node as usize] {
            continue;
        }
        // Towards the targets: relax the edges into `node`; from them, out.
        let edges: Vec<u32> = if reversed {
            (g.first_out[node as usize]..g.first_out[node as usize + 1]).collect()
        } else {
            g.in_edges(node as usize).map(|(edge, _)| edge).collect()
        };
        for edge in edges {
            let cost = f64::from(costs[edge as usize]);
            if !cost.is_finite() {
                continue;
            }
            let next = if reversed {
                g.edge_target[edge as usize]
            } else {
                g.edge_source(edge as usize)
            };
            if d + cost < dist[next as usize] {
                dist[next as usize] = d + cost;
                heap.push(Reverse((Key(d + cost), next)));
            }
        }
    }
    dist
}

/// Emergency and Tracked columns (plain, at override strength 1, the strict
/// destination-only pass, and with SAR R1 and R2) get potentials of their own
/// metric where the stored column's would be scaled below 0.9, and so do
/// Wheeled R5 columns, which the stored column cannot bound. Those
/// potentials are consistent on every edge the column can use and never
/// exceed the exact distance, towards and from every target set.
#[test]
fn own_metric_potentials_are_consistent_and_admissible() {
    let dir = tempdir().unwrap();
    let override_one = crate::RouteCostingOptions {
        emergency_override_strength: 1.0,
        ..Default::default()
    };
    let sar = sar_option(
        r#"{"relaxations":{"legal_access":{"values":["private","no","customers","military","forestry","agricultural"]},"wrong_way":{}}}"#,
    );
    let mut adopted = Vec::new();
    let paths = sar_stage2_sets();
    for (name, graph) in [
        ("costing", costing_grid_graph()),
        ("sar", sar_grid_graph(true)),
        ("paths", sar_path_grid_graph(true)),
    ] {
        let reader = persist(&graph, &dir.path().join(format!("{name}.mrt")));
        let package = &reader.package;
        let g = package.view();
        let nodes = (0..g.node_count as u32).collect::<Vec<_>>();
        let cases: Vec<(
            MobilityProfile,
            crate::RouteCostingOptions,
            bool,
            Option<&crate::RouteSarOptions>,
        )> = if name == "paths" {
            paths
                .iter()
                .map(|(_, sar)| {
                    (
                        MobilityProfile::Wheeled,
                        Default::default(),
                        true,
                        Some(sar),
                    )
                })
                .collect()
        } else {
            vec![
                (MobilityProfile::Emergency, Default::default(), true, None),
                (MobilityProfile::Emergency, override_one, true, None),
                (MobilityProfile::Emergency, Default::default(), false, None),
                (MobilityProfile::Tracked, Default::default(), true, None),
                (
                    MobilityProfile::Emergency,
                    Default::default(),
                    true,
                    Some(&sar),
                ),
                (
                    MobilityProfile::Tracked,
                    Default::default(),
                    true,
                    Some(&sar),
                ),
            ]
        };
        for (profile, costing, allow_destination_only, with_sar) in cases {
            let context = format!(
                "{name} {profile:?} {costing:?} {allow_destination_only} {:?}",
                with_sar.map(|sar| &sar.relaxations)
            );
            let relaxations = with_sar.map(|sar| {
                let options = crate::RouteOptions {
                    sar: Some(sar.clone()),
                    ..Default::default()
                };
                crate::sar::edge_relaxations(&options, profile).expect("relaxations")
            });
            let handle =
                package.request_column_sar(profile, &costing, allow_destination_only, relaxations);
            let columns::ColumnHandle::Derived(derived) = &handle else {
                panic!("{context}: a derived column");
            };
            let Some((base, factor)) = derived.potential else {
                panic!("{context}: no potentials");
            };
            if !matches!(base, columns::PotentialBase::Metric(_)) {
                // The stored column bounds it well enough as it is.
                assert!(factor >= 0.9, "{context}: factor {factor}");
                continue;
            }
            assert!(factor > 0.9999, "{context}: factor {factor}");
            adopted.push(context.clone());
            let column = handle.column(&g);
            let none = rustc_hash::FxHashMap::default();
            let plan = search::potential_plan(g, &column, &none, false).expect("plan");
            let costs = column
                .cost
                .iter()
                .map(|cost| f64::from(*cost))
                .collect::<Vec<_>>();
            // The exact distances of the metric, which counts turn floors.
            let floors = wayfarer_package::turn_cost::turn_floors(&*g);
            let floored = wayfarer_package::turn_cost::with_floors(column.cost, &floors);
            let scratch = <[std::cell::RefCell<cch::PotentialScratch>; 2]>::default();
            let mut checked = 0;
            for (targets, reversed) in nodes
                .chunks(4)
                .flat_map(|targets| [(targets, false), (targets, true)])
            {
                let potential = plan.potential(targets, reversed, &[], &scratch[0], &scratch[1]);
                let bound = |node: u32| potential.get(node);
                let at = format!("{context} {targets:?}");
                checked += assert_consistent(&g, &costs, reversed, bound, &at);
                let exact = exact_node_distances(&g, &floored, targets, reversed);
                for node in &nodes {
                    let (bound, exact) = (bound(*node), exact[*node as usize]);
                    assert!(
                        bound <= exact + 1e-6 * exact.max(1.0),
                        "{context} node {node} {targets:?} {reversed}: bound {bound} > exact {exact}"
                    );
                }
            }
            assert!(checked > 500, "{context}: {checked}");
        }
    }
    eprintln!("own metrics: {adopted:#?}");
    assert!(adopted.len() >= 16, "{adopted:#?}");
    assert_eq!(
        adopted
            .iter()
            .filter(|context| context.starts_with("paths"))
            .count(),
        paths.len(),
        "{adopted:#?}"
    );
}

/// SAR on Emergency and Tracked (R1, R2 and R4, alone and combined, with R3)
/// against the reference oracle: routes (bidirectional and forward only),
/// matrices in every mode and isochrones have its costs, bounded by the
/// potentials of the profiles' own metrics.
#[test]
fn sar_on_emergency_and_tracked_matches_the_reference() {
    use super::search::patch::dijkstra;
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let reader = persist(&sar_grid_graph(true), &dir.path().join("sar3.mrt"));
    let (oracle, compact) = engines(&reader);
    let points = sar_grid_points();
    let mut compared = 0;
    let mut used = std::collections::BTreeMap::<crate::SarRelaxationKind, usize>::new();
    for profile in [MobilityProfile::Emergency, MobilityProfile::Tracked] {
        for (name, sar) in sar_stage1_sets() {
            let configure = |request: &mut LegRequest| request.options.sar = Some(sar.clone());
            for origin in &points {
                for destination in &points {
                    if origin == destination {
                        continue;
                    }
                    let context = format!("{profile:?} {name} {origin:?} -> {destination:?}");
                    let expected = route(&oracle, *origin, *destination, profile, configure);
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
                            "{context} forward only {forward_only}: reference {} vs package {}",
                            expected.cost,
                            actual.cost
                        );
                        let report = actual.sar.as_ref().expect("a SAR report");
                        for used_relaxation in &report.uses {
                            *used.entry(used_relaxation.kind).or_default() += 1;
                        }
                        compared += 1;
                    }
                }
            }
            let mut request =
                crate::RouteMatrixRequest::new(points.clone(), points.clone(), profile);
            request.options.max_correlation_distance_m = 60;
            request.options.sar = Some(sar.clone());
            let reference = oracle.matrix(request.clone());
            for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
                test_mode::set(Some(mode));
                let actual = compact.matrix(request.clone());
                test_mode::set(None);
                assert_matrix_parity(&reference, &actual);
            }
            for origin in points.iter().take(4) {
                let mut request = grid_isochrone_request(profile, [20.0, 45.0, 90.0]);
                request.origin = *origin;
                request.options.sar = Some(sar.clone());
                let reference = oracle.isochrone(request.clone()).unwrap();
                let actual = compact.isochrone(request).unwrap();
                assert_isochrone_parity(
                    &reference,
                    &actual,
                    &format!("{profile:?} {name} {origin:?}"),
                );
            }
        }
    }
    eprintln!("SAR stage 3 parity: {compared} routes, uses {used:?}");
    for kind in [
        crate::SarRelaxationKind::LegalAccess,
        crate::SarRelaxationKind::WrongWay,
        crate::SarRelaxationKind::Barriers,
    ] {
        assert!(
            used.get(&kind).copied().unwrap_or(0) > 5,
            "{kind}: {used:?}"
        );
    }
}

/// Normal requests never use, nor snap onto, the roads kept for SAR: on
/// the grid with them their routes cost exactly what they cost on the grid
/// without them; matrices and isochrones too.
#[test]
fn roads_kept_for_sar_leave_normal_requests_unchanged() {
    let dir = tempdir().unwrap();
    let (with_graph, without_graph) = (sar_grid_graph(true), sar_grid_graph(false));
    let with = persist(&with_graph, &dir.path().join("with.mrt"));
    let without = persist(&without_graph, &dir.path().join("without.mrt"));
    let (with, without) = (
        RoutingEngine::from_package(with.package.clone()),
        RoutingEngine::from_package(without.package.clone()),
    );
    let points = sar_grid_points();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in &points {
            for destination in &points {
                if origin == destination {
                    continue;
                }
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                let left = route(&with, *origin, *destination, profile, |_| {});
                let right = route(&without, *origin, *destination, profile, |_| {});
                assert_eq!(left.is_some(), right.is_some(), "{context}");
                let (Some(left), Some(right)) = (left, right) else {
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
            }
        }
        assert_matrix_parity(
            &matrix(&with, points.clone(), points.clone(), profile),
            &matrix(&without, points.clone(), points.clone(), profile),
        );
        // Edge ids differ between the two packages: compare the reached
        // edges by (way, from node, to node).
        let request = grid_isochrone_request(profile, [20.0, 45.0, 90.0]);
        let reached = |engine: &RoutingEngine, graph: &RoadGraph| {
            let ids = graph
                .graph
                .edge_references()
                .map(|edge| {
                    let info = graph
                        .shared_edge_info(edge.weight().shared_edge_info_id)
                        .unwrap();
                    (
                        edge.weight().edge_id,
                        (
                            info.osm_way_id,
                            graph.graph.node(edge.source()).source_node_id,
                            graph.graph.node(edge.target()).source_node_id,
                        ),
                    )
                })
                .collect::<std::collections::HashMap<_, _>>();
            engine
                .isochrone(request.clone())
                .unwrap()
                .buckets
                .iter()
                .map(|bucket| {
                    let mut edges = bucket.edge_ids.iter().map(|id| ids[id]).collect::<Vec<_>>();
                    edges.sort_unstable();
                    edges
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            reached(&with, &with_graph),
            reached(&without, &without_graph),
            "{profile:?}"
        );
    }
}

/// Correlation snaps onto a road the law closes only for a SAR request
/// whose relaxations open it; `military` opens only when listed.
#[test]
fn correlation_snaps_onto_closed_roads_only_for_sar() {
    let dir = tempdir().unwrap();
    let graph = sar_grid_graph(true);
    let reader = persist(&graph, &dir.path().join("snap.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    let points = sar_grid_points();
    let closed_edges = graph
        .graph
        .edge_references()
        .filter(|edge| edge.weight().is_sar_only())
        .map(|edge| edge.weight().edge_id)
        .collect::<std::collections::BTreeSet<_>>();
    assert!(!closed_edges.is_empty());
    let snap = |point: GeoPoint, sar: Option<&str>| {
        let mut request = LegRequest::new(point, points[0], MobilityProfile::Wheeled);
        // Far enough that a legal road is within reach of every point.
        request.options.max_correlation_distance_m = 150;
        request.options.sar = sar.map(sar_option);
        compact.route_leg(request).unwrap()
    };
    for point in [points[6], points[7]] {
        let plain = snap(point, None);
        assert!(!closed_edges.contains(&plain.origin.edge_id), "{point:?}");
        assert!(plain.origin.distance_m > 10.0, "{point:?}");
    }
    let r1 = r#"{"relaxations":{"legal_access":{}}}"#;
    let closed_route = snap(points[6], Some(r1));
    assert!(closed_edges.contains(&closed_route.origin.edge_id));
    assert!(closed_route.origin.distance_m < 5.0);
    let report = closed_route.sar.unwrap();
    let use_ = &report.uses[0];
    assert_eq!(use_.kind, crate::SarRelaxationKind::LegalAccess);
    assert_eq!(use_.legal_tag.as_deref(), Some("access=no"));
    assert!(use_.added_cost_s > 0.0);
    // Military stays closed unless listed.
    let military = snap(points[7], Some(r1));
    assert!(!closed_edges.contains(&military.origin.edge_id));
    let listed = snap(
        points[7],
        Some(r#"{"relaxations":{"legal_access":{"values":["military"]}}}"#),
    );
    assert!(closed_edges.contains(&listed.origin.edge_id));
    assert_eq!(
        listed.sar.unwrap().uses[0].legal_tag.as_deref(),
        Some("access=military")
    );
}

/// R2 drives a one-way's walker edge against it at its factor plus the
/// entry time; R4 charges a gate where a way ends at it, not where the way
/// passes through, and never passes a bollard.
#[test]
fn sar_wrong_way_and_barriers_cost_and_report_what_they_do() {
    let dir = tempdir().unwrap();
    let graph = sar_grid_graph(true);
    let reader = persist(&graph, &dir.path().join("ww.mrt"));
    let compact = RoutingEngine::from_package(reader.package.clone());
    let route_with = |origin: GeoPoint, destination: GeoPoint, sar: Option<&str>| {
        route(
            &compact,
            origin,
            destination,
            MobilityProfile::Wheeled,
            |request| {
                request.options.sar = sar.map(sar_option);
            },
        )
        .unwrap()
    };
    let (lat, lng) = (GRID_LAT, GRID_LNG);
    // Along the one-way (3,1)->(3,2), from its east end to its west end.
    let (east, west) = (
        GeoPoint::new(lat[3] + 0.00002, lng[2] - 0.0002),
        GeoPoint::new(lat[3] + 0.00002, lng[1] + 0.0002),
    );
    let legal = route_with(east, west, None);
    let wrong = route_with(east, west, Some(r#"{"relaxations":{"wrong_way":{}}}"#));
    assert!(wrong.cost < legal.cost, "{} vs {}", wrong.cost, legal.cost);
    assert!(wrong.distance_m < legal.distance_m);
    let report = wrong.sar.unwrap();
    assert_eq!(report.uses.len(), 1, "{report:?}");
    assert_eq!(report.uses[0].kind, crate::SarRelaxationKind::WrongWay);
    assert_eq!(report.uses[0].legal_tag.as_deref(), Some("oneway=yes"));
    // The route starts on the wrong-way edge: no entry, only the factor
    // (x2: the added cost is the edge's own cost over its traversed piece).
    assert!((report.uses[0].added_cost_s * 2.0 - wrong.cost).abs() < 1e-3 * wrong.cost);
    // Entering it from the street before it costs the entry time too (the
    // vertical into its east end: the corner at (3,3) is a vehicle island,
    // walled off by the gate at (2,3), the bollard at (4,3) and closed ways).
    let before = GeoPoint::new((lat[2] + lat[3]) / 2.0, lng[2] + 0.00002);
    let entered = route_with(before, west, Some(r#"{"relaxations":{"wrong_way":{}}}"#));
    let report = entered.sar.unwrap();
    let wrong_way = report
        .uses
        .iter()
        .find(|used| used.kind == crate::SarRelaxationKind::WrongWay);
    if let Some(wrong_way) = wrong_way {
        assert!(wrong_way.added_cost_s >= 30.0, "{wrong_way:?}");
    }

    // Row 0 passes through the gate at (0,2): free along it under R4.
    let r4 = Some(r#"{"relaxations":{"barriers":{}}}"#);
    let (west0, east0) = (
        GeoPoint::new(0.00002, (lng[1] + lng[2]) / 2.0),
        GeoPoint::new(0.00002, (lng[2] + lng[3]) / 2.0),
    );
    let through = route_with(west0, east0, r4);
    let plain = route_with(west0, east0, None);
    assert_eq!(through.cost.to_bits(), plain.cost.to_bits());
    assert!(through.sar.unwrap().uses.is_empty());
    // Turning off it onto the vertical that ends at the gate pays the gate
    // (a cheap one: at 90 s the route goes round the block instead).
    let north = GeoPoint::new(lat[1] / 2.0, lng[2] + 0.00003);
    let plain_turn = route_with(west0, north, None);
    let around = route_with(west0, north, r4);
    assert!(around.cost > plain_turn.cost);
    assert!(around.sar.unwrap().uses.is_empty(), "round the gate");
    let turned = route_with(
        west0,
        north,
        Some(r#"{"relaxations":{"barriers":{"gate_s":1}}}"#),
    );
    assert_eq!(turned.edge_ids, plain_turn.edge_ids);
    let report = turned.sar.clone().unwrap();
    let gate = report
        .uses
        .iter()
        .find(|used| used.kind == crate::SarRelaxationKind::Barriers)
        .expect("the gate is charged");
    assert_eq!(gate.legal_tag.as_deref(), Some("barrier:gate"));
    assert_eq!(gate.added_cost_s, 1.0);
    assert_eq!(gate.geometry.len(), 1);
    // R4's 1 s replaces the gate's normal cost.
    assert!((turned.cost - plain_turn.cost - 1.0 + crate::GATE_VEHICLE_S).abs() < 1e-6);
    // No route passes the bollard at (4,3), every way ending there: normal
    // routing closes it to vehicles, and R4 never opens it.
    let (left, right) = (
        GeoPoint::new(lat[4] - 0.00002, (lng[2] + lng[3]) / 2.0),
        GeoPoint::new(lat[4] - 0.00002, (lng[3] + lng[4]) / 2.0),
    );
    let bollard = graph
        .graph
        .node_weights()
        .find(|node| node.source_node_id == Some(sar_grid_node(4, 3)))
        .unwrap();
    assert_eq!(
        bollard.barrier_class,
        wayfarer_package::sar::SarBarrierClass::MotorBlocking as u8
    );
    let detour = route_with(left, right, r4);
    let plain = route_with(left, right, None);
    let bollard_edges = graph
        .graph
        .edge_references()
        .filter(|edge| {
            [edge.source(), edge.target()]
                .iter()
                .any(|node| graph.graph.node(*node).source_node_id == Some(sar_grid_node(4, 3)))
        })
        .map(|edge| edge.weight().edge_id)
        .collect::<std::collections::BTreeSet<_>>();
    // No transition at the bollard: no two consecutive route edges meet
    // there.
    for route in [&detour, &plain] {
        let through = route
            .edge_ids
            .windows(2)
            .filter(|pair| bollard_edges.contains(&pair[0]) && bollard_edges.contains(&pair[1]))
            .count();
        assert_eq!(through, 0, "{:?}", route.edge_ids);
    }
    assert!(
        detour
            .sar
            .unwrap()
            .uses
            .iter()
            .all(|used| used.legal_tag.as_deref() != Some("barrier:motor_blocking"))
    );
}
