//! Walks on derived columns (`columns::ColumnMarks`)

use super::derived_columns::{ALL_TEST_PROFILES, costing_grid_graph, costing_option_sets};
use super::overlays::grid_overlay;
use super::sar_stage0::randomly_restricted_grid;
use super::search_core_fixes::small_graph;
use super::walks::{
    assert_profile_walks_match_per_edge, assert_walks_match_per_edge, piece_graph,
    piece_graph_with, piece_points,
};
use super::*;
use wayfarer_package::turn_cost;

/// Sets the mobility mode mask of every edge of OSM way `way` in `graph`.
fn set_way_modes(graph: &mut RoadGraph, way: i64, mask: u32) {
    let infos = graph
        .shared_edge_infos
        .iter()
        .filter(|info| info.osm_way_id == way)
        .map(|info| info.shared_edge_info_id)
        .collect::<Vec<_>>();
    let mut changed = 0;
    for edge in graph.graph.edge_indices() {
        changed += graph.graph.update_edge(edge, |edge| {
            let found = infos.contains(&edge.shared_edge_info_id);
            if found {
                edge.mobility_mode_mask = mask;
            }
            usize::from(found)
        });
    }
    assert!(changed > 0, "way {way}");
}

#[test]
fn derived_column_walks_match_with_options_and_profiles_without_a_column() {
    let dir = tempdir().unwrap();
    let reader = persist(
        &piece_graph(false, &[13, 21]),
        &dir.path().join("derived.mrt"),
    );
    // Every derived column here uses only edges its stored column uses.
    let profiles = [
        MobilityProfile::Emergency,
        MobilityProfile::Tracked,
        MobilityProfile::Legged,
    ];
    let (found, walked) =
        assert_profile_walks_match_per_edge(&reader, &piece_points(), &profiles, |_| {});
    assert!(found > 350 && walked > 0, "{found} routes, {walked} walked");
    let (found, walked) = assert_walks_match_per_edge(&reader, &piece_points(), |request| {
        request.options.costing.prefer_paved = 0.5;
        request.options.costing.avoid_gates = 1.0;
    });
    assert!(found > 250 && walked > 0, "{found} routes, {walked} walked");
}

#[test]
fn derived_column_walks_match_where_the_column_closes_a_chain_edge() {
    let dir = tempdir().unwrap();
    // The chain's middle segment (12 - 13) and a tree edge (21 - 22) are
    // for wheeled vehicles only: Tracked's column cannot use them and walks
    // with Wheeled's marks.
    let mut graph = piece_graph(false, &[]);
    set_way_modes(&mut graph, 103, MobilityMode::WHEELED);
    set_way_modes(&mut graph, 115, MobilityMode::WHEELED);
    let reader = persist(&graph, &dir.path().join("closed.mrt"));
    let (found, walked) = assert_profile_walks_match_per_edge(
        &reader,
        &piece_points(),
        &[MobilityProfile::Tracked],
        |_| {},
    );
    assert!(found > 100 && walked > 0, "{found} routes, {walked} walked");
}

#[test]
fn derived_column_walks_match_where_the_column_opens_an_edge_at_a_marked_node() {
    let dir = tempdir().unwrap();
    // A track from tree node 24 (the dead end off chain node 13) to junction
    // 5, for tracked vehicles only: Emergency's column (wheeled or tracked)
    // uses it, Wheeled's, whose marks Emergency borrows, does not. The dead
    // end at 24 is then no dead end: the whole piece, chain and trees, loses
    // its marks; the dead end 1 - 26 - 27 keeps them. With 5's other roads
    // but the one to 2 blocked, routes from the west to 5 run along the
    // chain into the dead end and over the track.
    let mut graph = piece_graph_with(false, &[], &[(24, 5)]);
    set_way_modes(&mut graph, 121, MobilityMode::TRACKED);
    let blocked = [(110, 1, 5), (112, 3, 5), (113, 4, 5)]
        .into_iter()
        .flat_map(|(way, a, b)| {
            [
                edge_between(&graph, way, a, b),
                edge_between(&graph, way, b, a),
            ]
        })
        .collect::<Vec<_>>();
    let reader = persist(&graph, &dir.path().join("opened.mrt"));
    let configure = |request: &mut LegRequest| {
        request
            .options
            .blocked_edge_ids
            .extend(blocked.iter().copied());
    };
    let mut points = piece_points();
    points.push(GeoPoint::new(0.0016, 0.006));
    let (found, _) = assert_profile_walks_match_per_edge(
        &reader,
        &points,
        &[MobilityProfile::Emergency],
        configure,
    );
    assert!(found > 100, "{found} routes");
    let (_, compact) = engines(&reader);
    let track = [edge_between(&graph, 121, 24, 5)];
    let taken = route(
        &compact,
        GeoPoint::new(0.002, 0.0),
        GeoPoint::new(0.0016, 0.006),
        MobilityProfile::Emergency,
        configure,
    )
    .expect("route");
    assert!(
        taken.edge_ids.iter().any(|id| track.contains(id)),
        "{:?}",
        taken.edge_ids
    );
}

/// An engine over the fixture's graph with a CCH order and the turn
/// potentials prepared for every profile (see `package::turn_cch`).
pub(super) fn turn_potential_engine(fixture: &Fixture, path: &Path) -> RoutingEngine {
    let file = path.with_file_name("turn-potentials.mrt");
    let options = PackageBuildOptions {
        cch_order: true,
        ..crate::test_support::test_options()
    };
    wayfarer_compiler::package_build::write_package(&fixture.graph, None, &file, &options).unwrap();
    let package = RoutingPackage::open(&file).unwrap();
    let stats = package
        .prepare_turn_potentials(&ALL_TEST_PROFILES)
        .expect("turn potentials");
    // Its edges, and copies for restrictions of several turns.
    assert!(stats.vertex_count >= package.counts().edge_count);
    assert!(stats.metric_count > 0);
    RoutingEngine::from_package(Arc::new(package))
}

/// Engines over the fixture's graph: one package without a CCH order (bounded
/// by the straight line alone), one with it (what the compiler writes by
/// default), its potentials prepared.
fn straight_line_and_potential_engines(
    fixture: &Fixture,
    path: &Path,
) -> (RoutingEngine, RoutingEngine) {
    let build = |name: &str, cch_order: bool| {
        let file = path.with_file_name(name);
        let options = PackageBuildOptions {
            cch_order,
            ..crate::test_support::test_options()
        };
        wayfarer_compiler::package_build::write_package(&fixture.graph, None, &file, &options)
            .unwrap();
        RoutingPackage::open(&file).unwrap()
    };
    let straight = build("straight-line.mrt", false);
    assert!(straight.file.view().cch_rank.is_empty());
    assert!(straight.prepare_potentials().is_none());
    let potentials = build("potentials.mrt", true);
    let stats = potentials.prepare_potentials().expect("potentials");
    assert_eq!(
        stats.column_count,
        potentials.file.view().edge_cost.len() / potentials.counts().edge_count
    );
    (
        RoutingEngine::from_package(Arc::new(straight)),
        RoutingEngine::from_package(Arc::new(potentials)),
    )
}

#[test]
fn cch_potentials_are_exact_node_distances() {
    let dir = tempdir().unwrap();
    let graphs = [
        ("grid", grid_graph()),
        ("costing", costing_grid_graph()),
        ("junction", junction_graph()),
        ("restricted", randomly_restricted_grid(7)),
    ];
    for (name, graph) in graphs {
        let fixture = persist(&graph, &dir.path().join(format!("{name}.mrt")));
        let package = &fixture.package;
        let view = package.file.view();
        let potentials = package.cch.prepare(&view).expect("potentials").clone();
        let (pairs, mismatches) = cch::exactness_mismatches(&view, &potentials);
        assert!(pairs > 0, "{name}");
        assert_eq!(mismatches, 0, "{name}: {mismatches} of {pairs} pairs");
    }
}

/// The package of `graph` in format 3, with every column's search arcs.
fn persist_with_search_arcs(graph: &RoadGraph, path: &Path) -> Fixture {
    let options = PackageBuildOptions {
        package_format: wayfarer_package::format::PackageFormat::V3,
        stored_potentials: Some(wayfarer_compiler::StoredPotentials::all()),
        ..crate::test_support::test_options()
    };
    let fixture = persist_with(graph, path, &options);
    let view = fixture.package.file.view();
    let potentials = fixture.package.cch.prepare(&view).expect("potentials");
    for column in 0..potentials.stored_column_count() {
        assert!(
            potentials
                .stored_metric(&view, column)
                .unwrap()
                .on_search_arcs()
        );
    }
    fixture
}

#[test]
fn stored_search_arcs_give_exact_node_distances() {
    let dir = tempdir().unwrap();
    let graphs = [
        ("grid", grid_graph()),
        ("costing", costing_grid_graph()),
        ("junction", junction_graph()),
        ("one-way", one_way_grid(5, 9)),
        ("restricted", randomly_restricted_grid(7)),
    ];
    for (name, graph) in graphs {
        let fixture = persist_with_search_arcs(&graph, &dir.path().join(format!("{name}.mrt")));
        let package = &fixture.package;
        let view = package.file.view();
        let potentials = package.cch.prepare(&view).expect("potentials").clone();
        let (pairs, mismatches) = cch::exactness_mismatches(&view, &potentials);
        assert!(pairs > 0, "{name}");
        assert_eq!(mismatches, 0, "{name}: {mismatches} of {pairs} pairs");
        // Distances between any two nodes, as gates and overlays ask for
        // them, are those of the metric customized on the whole topology.
        let nodes = (0..view.node_count as u32).collect::<Vec<_>>();
        for column in 0..potentials.stored_column_count() {
            let metric = potentials.stored_metric(&view, column).unwrap();
            let cost = &view.edge_cost[column * view.edge_count..(column + 1) * view.edge_count];
            let whole = potentials.topology(&view).unwrap().customize(&view, cost);
            for reversed in [false, true] {
                let [pruned, whole] = [metric, &whole]
                    .map(|metric| cch::GateDistances::new(metric, reversed, &nodes));
                for node in &nodes {
                    for (a, b) in pruned.from(*node).into_iter().zip(whole.from(*node)) {
                        assert!(a == b || (a - b).abs() <= 1e-9 * b, "{name}: {a} != {b}");
                    }
                }
            }
        }
    }
}

#[cfg(feature = "experimental-regions")]
#[test]
fn reads_ahead_of_potentials_name_what_they_read() {
    let dir = tempdir().unwrap();
    for (name, graph) in [
        ("grid", grid_graph()),
        ("one-way", one_way_grid(5, 9)),
        ("restricted", randomly_restricted_grid(7)),
    ] {
        let fixture = persist_with_search_arcs(&graph, &dir.path().join(format!("{name}.mrt")));
        let file = &fixture.package.file;
        let view = file.view();
        let potentials = fixture.package.cch.prepare(&view).expect("potentials");
        for column in 0..potentials.stored_column_count() {
            let metric = potentials.stored_metric(&view, column).unwrap();
            cch::check_reads_ahead(metric, file, |nodes| {
                let stored = potentials.stored_ancestors(&view, nodes, 16);
                let of = |lists: &[wayfarer_package::bundle_portals::Ancestors]| {
                    let mut lists = lists.iter().filter(|list| list.columns >> column & 1 != 0);
                    let runs = lists.next().expect("the column's").runs.clone();
                    assert!(lists.next().is_none());
                    runs
                };
                Some(of(&stored))
            });
            let cost = &view.edge_cost[column * view.edge_count..(column + 1) * view.edge_count];
            let whole = potentials.topology(&view).unwrap().customize(&view, cost);
            cch::check_reads_ahead(&whole, file, |_| None);
        }
    }
}

/// A `side` x `side` grid of two-node ways, each one-way either way or
/// two-way at random (half the one-ways motorways), some doubled by a second
/// way, plus a small separate
/// cluster: the node graph has lone in-edges, repeated neighbours and two
/// components.
fn one_way_grid(seed: u64, side: i64) -> RoadGraph {
    let mut seed = seed;
    let mut below = |bound: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % bound
    };
    let id = |i: i64, j: i64| i * side + j + 1;
    let at = |i: i64, j: i64| (i as f64 * 0.001, j as f64 * 0.0013);
    let mut ways = Vec::new();
    // One-way motorways have edges without a twin (no mode goes against
    // them); one-way residential streets are still walked both ways.
    let mut push = |a: (i64, i64), b: (i64, i64), access: DirectionalAccess| {
        let way_id = ways.len() as i64 + 1;
        let motorway = access != DirectionalAccess::Both && way_id % 2 == 0;
        let road_type = if motorway {
            RoadType::Motorway
        } else {
            RoadType::Residential
        };
        let base = way(
            way_id,
            at(a.0, a.1),
            at(b.0, b.1),
            id(a.0, a.1),
            id(b.0, b.1),
            road_type,
            access,
        );
        ways.push(if motorway {
            RoutableWay {
                highway: Some("motorway".into()),
                ..base
            }
        } else {
            base
        });
    };
    for i in 0..side {
        for j in 0..side {
            for (di, dj) in [(0, 1), (1, 0)] {
                let (bi, bj) = (i + di, j + dj);
                if bi >= side || bj >= side {
                    continue;
                }
                let access = match below(4) {
                    0 => DirectionalAccess::Forward,
                    1 => DirectionalAccess::Backward,
                    _ => DirectionalAccess::Both,
                };
                push((i, j), (bi, bj), access);
                if below(8) == 0 {
                    push((bi, bj), (i, j), DirectionalAccess::Forward);
                }
            }
        }
    }
    // The separate cluster, far off.
    for (a, b) in [
        ((40, 40), (40, 41)),
        ((40, 41), (41, 41)),
        ((41, 41), (40, 40)),
    ] {
        push(a, b, DirectionalAccess::Forward);
    }
    small_graph("one-way-grid", ways)
}

/// The topology built in parallel has the same arrays as the node graph's
/// elimination with per-node lists, on any number of threads (its chunks
/// and tasks are tiny in tests, so even these small packages are split).
#[test]
fn cch_topology_matches_the_reference_build() {
    let dir = tempdir().unwrap();
    let graphs = [
        ("grid", grid_graph()),
        ("costing", costing_grid_graph()),
        ("junction", junction_graph()),
        ("restricted", randomly_restricted_grid(7)),
        ("restricted-2", randomly_restricted_grid(11)),
        ("one-way", one_way_grid(5, 12)),
        ("one-way-2", one_way_grid(9, 17)),
    ];
    let mut lone = 0;
    for (name, graph) in graphs {
        let fixture = persist(&graph, &dir.path().join(format!("{name}.mrt")));
        let view = fixture.package.file.view();
        lone += view.lone_in_edge.len();
        let (reference, reference_stats) =
            cch::CchTopology::build_reference(&view).expect("topology");
        for threads in [1, 2, 3, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let (built, stats) = pool
                .install(|| cch::CchTopology::build(&view))
                .expect("topology");
            assert!(built.same_arrays(&reference), "{name}, {threads} threads");
            assert_eq!(stats.arc_count, reference_stats.arc_count, "{name}");
            assert_eq!(
                stats.elimination_tree_height, reference_stats.elimination_tree_height,
                "{name}"
            );
        }
    }
    assert!(lone > 0, "the graphs have edges without a twin");
}

/// Parallel customization gives the bits of nodes relaxed one at a time, in
/// level order, on any number of threads: the wide levels, the narrow top
/// and split nodes alike (their thresholds are tiny in tests).
#[test]
fn cch_customization_matches_the_sequential_one() {
    let dir = tempdir().unwrap();
    let graphs = [
        ("grid", grid_graph()),
        ("costing", costing_grid_graph()),
        ("junction", junction_graph()),
        ("restricted", randomly_restricted_grid(7)),
        ("restricted-2", randomly_restricted_grid(11)),
    ];
    let bits = |weights: &[f32]| weights.iter().map(|w| w.to_bits()).collect::<Vec<_>>();
    for (name, graph) in graphs {
        let fixture = persist(&graph, &dir.path().join(format!("{name}.mrt")));
        let view = fixture.package.file.view();
        let (topology, _) = cch::CchTopology::build(&view).expect("topology");
        let topology = Arc::new(topology);
        let columns = view.edge_cost.len() / view.edge_count;
        assert!(columns > 0, "{name}");
        for column in 0..columns {
            let cost = &view.edge_cost[column * view.edge_count..(column + 1) * view.edge_count];
            // Every other edge a little dearer, so that parallel edges and
            // triangles compete.
            let skewed = cost
                .iter()
                .enumerate()
                .map(|(edge, cost)| cost * (1.0 + (edge % 3) as f32 * 0.37))
                .collect::<Vec<_>>();
            let floors = turn_cost::turn_floors(&view);
            for cost in [cost, skewed.as_slice()] {
                let floored = turn_cost::with_floors(cost, &floors);
                let (up, down) = topology.customize_sequential(&view, &floored);
                assert_pushing_matches(&view, &topology, &floored, (&up, &down), name);
                for threads in [1, 4] {
                    let pool = rayon::ThreadPoolBuilder::new()
                        .num_threads(threads)
                        .build()
                        .unwrap();
                    let metric = pool.install(|| topology.customize(&view, cost));
                    let (got_up, got_down) = metric.weights();
                    assert_eq!(bits(got_up), bits(&up), "{name} column {column}, {threads}");
                    assert_eq!(
                        bits(got_down),
                        bits(&down),
                        "{name} column {column}, {threads}"
                    );
                }
            }
        }
    }
}

/// Customizing by pushing gives `expected`, the bits of the pulled weights.
fn assert_pushing_matches(
    view: &crate::package::Sections<'_>,
    arcs: &wayfarer_package::cch::CchArcs,
    cost: &[f32],
    expected: (&[f32], &[f32]),
    name: &str,
) {
    use wayfarer_package::cch_push::{TreeLevels, customize_pushing};
    let bits = |weights: &[f32]| weights.iter().map(|w| w.to_bits()).collect::<Vec<_>>();
    let levels = TreeLevels::of(arcs);
    for threads in [1, 4] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let (up, down) = pool
            .install(|| {
                customize_pushing(arcs, &levels, |v, add| {
                    for e in view.first_out[v as usize]..view.first_out[v as usize + 1] {
                        add(view.edge_target[e as usize], cost[e as usize]);
                    }
                })
            })
            .expect("every edge has an arc");
        assert_eq!(bits(&up), bits(expected.0), "{name}, {threads}");
        assert_eq!(bits(&down), bits(expected.1), "{name}, {threads}");
    }
}

/// On the Mobile profile the potentials drop the arrays only customization
/// reads once a customization ends, and build them again for the next one;
/// the metrics are the same bits as on the Desktop profile, which keeps
/// them.
#[test]
fn mobile_potentials_drop_customization_arrays() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("costing.mrt");
    let fixture = persist(&costing_grid_graph(), &path);
    let desktop = &fixture.package;
    let mobile = RoutingPackage::open_with_profile(&path, RoutePackageMemoryProfile::Mobile)
        .expect("package");
    let (desktop_view, mobile_view) = (desktop.view(), mobile.view());
    let desktop_cch = desktop_view.cch.expect("potentials");
    let mobile_cch = mobile_view.cch.expect("potentials");
    // Built with the topology, they stay until the first customization ends.
    assert!(
        mobile_cch
            .topology(&mobile_view)
            .unwrap()
            .held_arrays()
            .is_some()
    );
    let bits = |weights: &[f32]| weights.iter().map(|w| w.to_bits()).collect::<Vec<_>>();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let column = desktop.file().column_for(profile).unwrap();
        let ours = mobile_cch.stored_metric(&mobile_view, column).unwrap();
        assert!(
            mobile_cch
                .topology(&mobile_view)
                .unwrap()
                .held_arrays()
                .is_none(),
            "{profile:?}"
        );
        let theirs = desktop_cch.stored_metric(&desktop_view, column).unwrap();
        assert_eq!(
            bits(ours.weights().0),
            bits(theirs.weights().0),
            "{profile:?}"
        );
        assert_eq!(
            bits(ours.weights().1),
            bits(theirs.weights().1),
            "{profile:?}"
        );
    }
    assert!(
        desktop_cch
            .topology(&desktop_view)
            .unwrap()
            .held_arrays()
            .is_some()
    );
    let (mobile_stats, desktop_stats) = (
        mobile.prepare_potentials().unwrap(),
        desktop.prepare_potentials().unwrap(),
    );
    assert_eq!(mobile_stats.column_count, desktop_stats.column_count);
    assert!(mobile_stats.heap_bytes < desktop_stats.heap_bytes);
}

/// Searches customize a stored column's metric on first use, and only the
/// columns they use; `prepare_potentials` customizes all of them. Threads
/// asking for a metric at once, from inside rayon, all get the one stored.
#[test]
fn cch_stored_metrics_are_customized_on_first_use() {
    let dir = tempdir().unwrap();
    let fixture = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let reader = &fixture.package;
    let view = reader.view();
    let potentials = view.cch.expect("potentials");
    let columns = potentials.stored_column_count();
    assert!(columns >= 2);
    assert_eq!(potentials.stats().column_count, 0);
    let wheeled = reader.file().column_for(MobilityProfile::Wheeled).unwrap();
    let handle = reader.request_column(MobilityProfile::Wheeled, &Default::default(), true);
    handle.column(&view);
    assert_eq!(potentials.stats().column_count, 1);
    let first = potentials.stored_metric(&view, wheeled).unwrap() as *const _;
    let foot = reader.file().column_for(MobilityProfile::OnFoot).unwrap();
    assert_ne!(foot, wheeled);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let all = pool.install(|| {
        use rayon::prelude::*;
        (0..64)
            .into_par_iter()
            .map(|_| potentials.stored_metric(&view, foot).unwrap() as *const _ as usize)
            .collect::<Vec<_>>()
    });
    assert!(all.iter().all(|metric| *metric == all[0]));
    assert_eq!(potentials.stats().column_count, 2);
    assert_eq!(
        potentials.stored_metric(&view, wheeled).unwrap() as *const _,
        first
    );
    let stats = reader.prepare_potentials().unwrap();
    assert_eq!(stats.column_count, columns);
    assert!(stats.heap_bytes > 0);
}

/// A potential scratch keeps its memo for the next potential with the same
/// metric, direction and targets, and only for it: each potential reads the
/// same values, bit for bit, as one on a fresh scratch.
#[test]
fn cch_potentials_reuse_a_memo_only_for_the_same_query() {
    use std::cell::RefCell;
    let dir = tempdir().unwrap();
    let fixture = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let package = &fixture.package;
    let view = package.file.view();
    let potentials = package.cch.prepare(&view).expect("potentials").clone();
    assert!(potentials.stored_column_count() >= 2);
    let (a, b) = (0u32, view.node_count as u32 - 1);
    let queries = [
        (0, false, vec![(a, 0.0)]),
        (0, false, vec![(a, 0.0)]),
        (0, true, vec![(a, 0.0)]),
        (1, true, vec![(a, 0.0)]),
        (1, true, vec![(a, 0.0), (b, 2.5)]),
        (1, true, vec![(a, 0.0), (b, 3.5)]),
        (0, false, vec![(b, 0.0)]),
        (0, false, vec![(a, 0.0)]),
    ];
    let shared = RefCell::new(cch::PotentialScratch::default());
    for (metric, reversed, targets) in &queries {
        let metric = potentials.stored_metric(&view, *metric).unwrap();
        let fresh = RefCell::new(cch::PotentialScratch::default());
        let expected = cch::CchPotential::new(metric, targets, *reversed, 0.5, &fresh);
        let actual = cch::CchPotential::new(metric, targets, *reversed, 0.5, &shared);
        for node in 0..view.node_count as u32 {
            assert_eq!(
                actual.get(node).to_bits(),
                expected.get(node).to_bits(),
                "{reversed} {targets:?}: node {node}"
            );
        }
    }
}

/// Freeing a scratch's pages drops its memo: the next potential for the
/// same query is computed again rather than read from pages that are gone.
#[test]
fn cch_potential_scratch_forgets_on_release() {
    use std::cell::RefCell;
    let dir = tempdir().unwrap();
    let fixture = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let package = &fixture.package;
    let view = package.file.view();
    let potentials = package.cch.prepare(&view).expect("potentials").clone();
    let metric = potentials.stored_metric(&view, 0).unwrap();
    let targets = vec![(0u32, 0.0)];
    let kept = RefCell::new(cch::PotentialScratch::default());
    for release in [false, true, false] {
        if release {
            kept.borrow_mut().release();
            assert_eq!(kept.borrow().page_bytes(), 0);
        }
        let fresh = RefCell::new(cch::PotentialScratch::default());
        let expected = cch::CchPotential::new(metric, &targets, false, 0.5, &fresh);
        let actual = cch::CchPotential::new(metric, &targets, false, 0.5, &kept);
        for node in 0..view.node_count as u32 {
            assert_eq!(
                actual.get(node).to_bits(),
                expected.get(node).to_bits(),
                "release {release}: node {node}"
            );
        }
        assert!(kept.borrow().page_bytes() > 0);
    }
}

#[test]
fn via_candidates_match_the_reference_listing() {
    let dir = tempdir().unwrap();
    let graphs = [
        ("grid", grid_graph()),
        ("costing", costing_grid_graph()),
        ("junction", junction_graph()),
        ("one-way", one_way_grid(5, 9)),
        ("restricted", randomly_restricted_grid(7)),
    ];
    let mut listed = 0usize;
    let fixtures = graphs.iter().flat_map(|(name, graph)| {
        let path = |kind| dir.path().join(format!("{name}-{kind}.mrt"));
        [
            (name, persist(graph, &path("built"))),
            (name, persist_with_search_arcs(graph, &path("stored"))),
        ]
    });
    for (name, fixture) in fixtures {
        let package = &fixture.package;
        let view = package.file.view();
        // With the tables the second query makes, and without (Mobile).
        let caches = [true, false].map(cch::CchCache::new);
        let columns = |cache: &cch::CchCache| {
            let potentials = cache.prepare(&view).expect("potentials").clone();
            (0..potentials.stored_column_count()).map(move |column| (potentials.clone(), column))
        };
        for (potentials, column) in caches.iter().flat_map(columns) {
            let metric = potentials.stored_metric(&view, column).unwrap();
            let costs = &view.edge_cost[column * view.edge_count..(column + 1) * view.edge_count];
            // Every source, but only some on the largest network.
            let step = if view.node_count > 50 { 11 } else { 1 };
            for source in (0..view.node_count as u32).step_by(step) {
                for target in 0..view.node_count as u32 {
                    // Both trees in one sweep: the two sweeps' values, bit for bit.
                    let both = metric.both_to_all(source, target);
                    let from = metric.one_to_all(source, false);
                    let to = metric.one_to_all(target, true);
                    assert!(
                        both.iter()
                            .zip(from.iter().zip(&to))
                            .all(|(pair, (f, t))| pair[0].to_bits() == f.to_bits()
                                && pair[1].to_bits() == t.to_bits()),
                        "{name}: trees {source} -> {target}"
                    );
                    let excluded = [
                        rustc_hash::FxHashSet::default(),
                        (0..view.edge_count as u32).step_by(5).collect(),
                    ];
                    for excluded in &excluded {
                        for (max_ratio, min_plateau) in [(1.6, 0.15), (3.0, 0.0)] {
                            let expected = cch::via_candidates_reference(
                                &view,
                                metric,
                                costs,
                                source,
                                target,
                                max_ratio,
                                min_plateau,
                                excluded,
                            );
                            let mut candidates = cch::via_plateaus(
                                &view,
                                metric,
                                cch::MetricCosts::Stored(costs),
                                source,
                                target,
                                max_ratio,
                                min_plateau,
                                excluded,
                            );
                            candidates.extend(cch::via_singles(
                                &view,
                                metric,
                                cch::MetricCosts::Stored(costs),
                                source,
                                target,
                                max_ratio,
                                excluded,
                            ));
                            assert_eq!(candidates, expected, "{name}: {source} -> {target}");
                            listed += candidates.len();
                        }
                    }
                }
            }
        }
    }
    assert!(listed > 0);
}

#[test]
fn routes_bounded_by_cch_potentials_equal_routes_bounded_by_the_straight_line() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("costing.mrt");
    let graph = costing_grid_graph();
    let fixture = persist(&graph, &path);
    let (straight, node_potentials) = straight_line_and_potential_engines(&fixture, &path);
    let turn_potentials = turn_potential_engine(&fixture, &path);
    let points = grid_points()
        .into_iter()
        .chain(many_grid_targets().into_iter().step_by(30))
        .collect::<Vec<_>>();
    let mut per_edge = crate::RouteOptions::default();
    apply_per_edge_options(&graph, &mut per_edge);
    let overlay = grid_overlay(&graph);
    let (mut compared, mut straight_visited, mut potential_visited) = (0usize, 0usize, 0usize);
    for (name, costing) in costing_option_sets() {
        for variant in [
            "plain",
            "per-edge",
            "scaled",
            "alternatives",
            "overlay",
            "overlay-per-edge",
        ] {
            if matches!(variant, "alternatives" | "overlay" | "overlay-per-edge")
                && name != "default"
            {
                continue;
            }
            // "scaled": the per-edge options past the gate limit, bounded by
            // scaling instead of gates.
            search::gates::force_gate_limit((variant == "scaled").then_some(0));
            for profile in ALL_TEST_PROFILES {
                for origin in &points {
                    for destination in &points {
                        if origin == destination {
                            continue;
                        }
                        let request = || {
                            let mut request = LegRequest::new(*origin, *destination, profile);
                            if matches!(variant, "per-edge" | "scaled" | "overlay-per-edge") {
                                request.options = per_edge.clone();
                            }
                            if variant.starts_with("overlay") {
                                request.options.dynamic_overlay = Some(overlay.clone());
                            }
                            request.options.max_correlation_distance_m = 60;
                            request.options.costing = costing;
                            if variant == "alternatives" {
                                request.options.alternatives.requested_alternative_count = 2;
                            }
                            request
                        };
                        for (bound, potentials) in
                            [("node", &node_potentials), ("turn", &turn_potentials)]
                        {
                            let context = format!(
                                "{bound}: {name} {variant} {profile:?} {origin:?} -> {destination:?}"
                            );
                            let expected = straight.route_leg(request());
                            let actual = potentials.route_leg(request());
                            match (expected, actual) {
                                (Ok(expected), Ok(actual)) => {
                                    compared += 1;
                                    straight_visited += expected.diagnostics.visited_edge_count;
                                    potential_visited += actual.diagnostics.visited_edge_count;
                                    assert!(
                                        (expected.cost - actual.cost).abs()
                                            <= 1e-9 * expected.cost.max(1.0),
                                        "{context}: straight line {} vs potentials {}",
                                        expected.cost,
                                        actual.cost
                                    );
                                    assert_eq!(expected.edge_ids, actual.edge_ids, "{context}");
                                    // Alternatives differ by design: with potentials
                                    // they go through via edges (see
                                    // `via_alternatives_are_valid_routes_within_the_policy`).
                                }
                                (Err(expected), Err(actual)) => {
                                    // Visited counts differ by design.
                                    assert_eq!(
                                        std::mem::discriminant(&expected.error),
                                        std::mem::discriminant(&actual.error),
                                        "{context}: {:?} vs {:?}",
                                        expected.error,
                                        actual.error
                                    );
                                }
                                (expected, actual) => panic!(
                                    "{context}: straight line {:?} vs potentials {:?}",
                                    expected.map(|result| result.cost).map_err(|f| f.error),
                                    actual.map(|result| result.cost).map_err(|f| f.error)
                                ),
                            }
                        }
                    }
                }
            }
        }
    }
    search::gates::force_gate_limit(None);
    assert!(compared > 500, "only {compared} routes");
    // Under `WAYFARER_POTENTIALS=off` both engines bound with the straight
    // line.
    assert!(
        crate::debug::potentials_off() || potential_visited < straight_visited,
        "potentials visited {potential_visited} edges, the straight line {straight_visited}"
    );
}

#[test]
fn routes_under_random_complex_restrictions_are_unchanged_by_cch_potentials() {
    let dir = tempdir().unwrap();
    let points = grid_points()
        .into_iter()
        .chain(many_grid_targets().into_iter().step_by(5))
        .collect::<Vec<_>>();
    for seed in 1..=4 {
        let path = dir.path().join(format!("restricted-{seed}.mrt"));
        let fixture = persist(&randomly_restricted_grid(seed), &path);
        let (straight, node_potentials) = straight_line_and_potential_engines(&fixture, &path);
        let turn_potentials = turn_potential_engine(&fixture, &path);
        for (potentials, profile) in [
            (&node_potentials, MobilityProfile::Wheeled),
            (&node_potentials, MobilityProfile::OnFoot),
            (&turn_potentials, MobilityProfile::Wheeled),
            (&turn_potentials, MobilityProfile::OnFoot),
        ] {
            for origin in &points {
                for destination in &points {
                    if origin == destination {
                        continue;
                    }
                    let context = format!("seed {seed} {profile:?} {origin:?} -> {destination:?}");
                    let expected = route(&straight, *origin, *destination, profile, |_| {});
                    let actual = route(potentials, *origin, *destination, profile, |_| {});
                    assert_eq!(expected.is_some(), actual.is_some(), "{context}");
                    let (Some(expected), Some(actual)) = (expected, actual) else {
                        continue;
                    };
                    assert!(
                        (expected.cost - actual.cost).abs() <= 1e-9 * expected.cost.max(1.0),
                        "{context}: straight line {} vs potentials {}",
                        expected.cost,
                        actual.cost
                    );
                    assert_eq!(expected.edge_ids, actual.edge_ids, "{context}");
                }
            }
        }
        // The turn matrix checks its paths against the complex restrictions.
        for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
            let request = || {
                let mut request =
                    crate::RouteMatrixRequest::new(points.clone(), points.clone(), profile);
                request.include_edge_ids = false;
                request
            };
            let expected = straight.matrix(request());
            crate::matrix::test_mode::set_turns(Some(true));
            let actual = turn_potentials.matrix(request());
            crate::matrix::test_mode::set_turns(None);
            for (expected, actual) in expected.cells.iter().zip(&actual.cells) {
                let context = format!(
                    "seed {seed} {profile:?} matrix cell {} -> {}",
                    expected.source_index, expected.target_index
                );
                assert_eq!(expected.status, actual.status, "{context}");
                if let (Some(expected), Some(actual)) = (expected.cost, actual.cost) {
                    assert!(
                        (expected - actual).abs() <= 1e-9 * expected.max(1.0),
                        "{context}: straight line {expected} vs turn matrix {actual}"
                    );
                }
            }
        }
    }
}

#[test]
fn matrices_bounded_by_cch_potentials_equal_matrices_bounded_by_the_straight_line() {
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let path = dir.path().join("costing.mrt");
    let graph = costing_grid_graph();
    let fixture = persist(&graph, &path);
    let (straight, potentials) = straight_line_and_potential_engines(&fixture, &path);
    let turn_potentials = turn_potential_engine(&fixture, &path);
    let sources = grid_points();
    let targets = many_grid_targets()
        .into_iter()
        .step_by(4)
        .collect::<Vec<_>>();
    let mut per_edge = crate::RouteOptions::default();
    apply_per_edge_options(&graph, &mut per_edge);
    let overlay = grid_overlay(&graph);
    let mut cells = 0usize;
    for (name, costing) in costing_option_sets() {
        for variant in ["plain", "per-edge", "overlay"] {
            for profile in ALL_TEST_PROFILES {
                for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
                    let request = || {
                        let mut request = crate::RouteMatrixRequest::new(
                            sources.clone(),
                            targets.clone(),
                            profile,
                        );
                        if variant == "per-edge" {
                            request.options = per_edge.clone();
                        }
                        if variant == "overlay" {
                            request.options.dynamic_overlay = Some(overlay.clone());
                        }
                        request.options.max_correlation_distance_m = 60;
                        request.options.costing = costing;
                        request
                    };
                    test_mode::set(Some(mode));
                    let expected = straight.matrix(request());
                    let node = potentials.matrix(request());
                    // Pairwise: the turn CCH's many-to-many for every cell
                    // it stands for, the rest searched.
                    test_mode::set_turns(Some(mode == MatrixMode::Pairwise));
                    let turn = turn_potentials.matrix(request());
                    test_mode::set_turns(None);
                    test_mode::set(None);
                    for (bound, actual) in [("node", node), ("turn", turn)] {
                        let context = format!("{bound}: {name} {variant} {profile:?} {mode:?}");
                        assert_eq!(expected.cells.len(), actual.cells.len(), "{context}");
                        for (expected, actual) in expected.cells.iter().zip(&actual.cells) {
                            let cell = format!(
                                "{context} cell {} -> {}",
                                expected.source_index, expected.target_index
                            );
                            assert_eq!(expected.status, actual.status, "{cell}");
                            assert_eq!(expected.failure_reason, actual.failure_reason, "{cell}");
                            if let (Some(a), Some(b)) = (expected.cost, actual.cost) {
                                assert!((a - b).abs() <= 1e-9 * a.max(1.0), "{cell}: {a} vs {b}");
                                cells += 1;
                            }
                            // An overlay path may list an edge once per fragment
                            // it runs along: equal paths, other stops.
                            let mut expected_edges = expected.edge_ids.clone();
                            let mut actual_edges = actual.edge_ids.clone();
                            expected_edges.dedup();
                            actual_edges.dedup();
                            assert_eq!(expected_edges, actual_edges, "{cell}");
                        }
                    }
                }
            }
        }
    }
    assert!(cells > 1_000, "only {cells} cells");
}

/// Matrices bounded by the request's own costs customized (M4) find the
/// cells the straight line does: discounts (per-edge options, and a random
/// discount on many edges), past the gate limit too, pairwise and in rows.
#[test]
fn matrices_bounded_by_the_request_metric_equal_matrices_bounded_by_the_straight_line() {
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let path = dir.path().join("costing.mrt");
    let graph = costing_grid_graph();
    let fixture = persist(&graph, &path);
    let (straight, potentials) = straight_line_and_potential_engines(&fixture, &path);
    let sources = grid_points();
    let targets = many_grid_targets()
        .into_iter()
        .step_by(4)
        .collect::<Vec<_>>();
    let mut per_edge = crate::RouteOptions::default();
    apply_per_edge_options(&graph, &mut per_edge);
    // Every other edge discounted at random, on top of the per-edge options.
    let mut discounted = per_edge.clone();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for edge in graph.graph.edge_references() {
        let edge_id = edge.weight().edge_id;
        if next() < 0.5 && !discounted.edge_cost_multipliers.contains_key(&edge_id) {
            discounted
                .edge_cost_multipliers
                .insert(edge_id, 0.2 + 0.7 * next());
        }
    }
    let mut cells = 0usize;
    for (name, costing) in costing_option_sets() {
        for (variant, options) in [("per-edge", &per_edge), ("discounted", &discounted)] {
            for fallback in [false, true] {
                search::gates::force_gate_limit(fallback.then_some(0));
                for profile in ALL_TEST_PROFILES {
                    for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
                        let request = || {
                            let mut request = crate::RouteMatrixRequest::new(
                                sources.clone(),
                                targets.clone(),
                                profile,
                            );
                            request.options = options.clone();
                            request.options.max_correlation_distance_m = 60;
                            request.options.costing = costing;
                            request
                        };
                        test_mode::set(Some(mode));
                        let expected = straight.matrix(request());
                        test_mode::set_request_metric(Some(true));
                        let actual = potentials.matrix(request());
                        test_mode::set_request_metric(None);
                        test_mode::set(None);
                        let context = format!("{name} {variant} {fallback} {profile:?} {mode:?}");
                        assert_eq!(expected.cells.len(), actual.cells.len(), "{context}");
                        for (expected, actual) in expected.cells.iter().zip(&actual.cells) {
                            let cell = format!(
                                "{context} cell {} -> {}",
                                expected.source_index, expected.target_index
                            );
                            assert_eq!(expected.status, actual.status, "{cell}");
                            assert_eq!(expected.failure_reason, actual.failure_reason, "{cell}");
                            if let (Some(a), Some(b)) = (expected.cost, actual.cost) {
                                assert!((a - b).abs() <= 1e-9 * a.max(1.0), "{cell}: {a} vs {b}");
                                cells += 1;
                            }
                            assert_eq!(expected.edge_ids, actual.edge_ids, "{cell}");
                        }
                    }
                }
            }
        }
    }
    search::gates::force_gate_limit(None);
    assert!(cells > 1_000, "only {cells} cells");
}

/// Via-edge alternatives (packages with CCH potentials): every alternative
/// is a connected path (from any of the endpoints' candidates) that breaks no
/// restriction, differs from the primary and the other alternatives, and
/// keeps to the policy's sharing limit and (up to approach costs, which the
/// policy counts and reported costs leave out) its cost limit.
#[test]
fn via_alternatives_are_valid_routes_within_the_policy() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("costing.mrt");
    let graph = costing_grid_graph();
    let fixture = persist(&graph, &path);
    let (_, potentials) = straight_line_and_potential_engines(&fixture, &path);
    let view = potentials.route_graph_view().routing_package().view();
    let points = grid_points()
        .into_iter()
        .chain(many_grid_targets().into_iter().step_by(13))
        .collect::<Vec<_>>();
    let policy = crate::RouteAlternativePolicy {
        requested_alternative_count: 2,
        ..Default::default()
    }
    .normalized();
    let mut found = 0usize;
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in &points {
            for destination in &points {
                if origin == destination {
                    continue;
                }
                let Some(primary) = route(&potentials, *origin, *destination, profile, |request| {
                    request.options.alternatives = policy;
                }) else {
                    continue;
                };
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                let mut seen = vec![primary.edge_ids.clone()];
                for alternative in &primary.alternatives {
                    found += 1;
                    assert!(
                        !seen.contains(&alternative.edge_ids),
                        "{context}: duplicate"
                    );
                    seen.push(alternative.edge_ids.clone());
                    let edges = alternative
                        .edge_ids
                        .iter()
                        .map(|id| view.edge_for_id(*id).expect("package edge"))
                        .collect::<Vec<_>>();
                    for pair in edges.windows(2) {
                        assert_eq!(
                            view.edge_target[pair[0] as usize],
                            view.edge_source(pair[1] as usize),
                            "{context}: not connected"
                        );
                    }
                    assert!(
                        view.restriction_violations(&edges, view.profile_bit(profile))
                            .is_empty(),
                        "{context}: breaks a restriction"
                    );
                    assert!(
                        alternative.cost
                            <= policy.max_cost_ratio * primary.cost * (1.0 + 1e-9) + 1.0,
                        "{context}: cost {} against {}",
                        alternative.cost,
                        primary.cost
                    );
                    assert!(
                        alternative.shared_edge_ratio <= policy.max_shared_edge_ratio + 1e-9,
                        "{context}"
                    );
                }
            }
        }
    }
    assert!(found > 20, "only {found} alternatives");
}

/// A no-go line across the primary road between columns 1 and 2, and a
/// slow-go square around the grid's centre node.
fn grid_overlays() -> Vec<crate::RouteOverlay> {
    let mut slow = crate::RouteOverlay::new(
        crate::RouteOverlayGeometryKind::Polygon,
        vec![
            GeoPoint::new(0.0027, 0.0025),
            GeoPoint::new(0.0027, 0.0033),
            GeoPoint::new(0.0019, 0.0033),
            GeoPoint::new(0.0019, 0.0025),
        ],
        crate::RouteOverlayPolicy::SlowGo,
        5,
    );
    slow.cost_multiplier = Some(4.0);
    vec![
        crate::RouteOverlay::new(
            crate::RouteOverlayGeometryKind::Line,
            vec![GeoPoint::new(0.0018, 0.0023), GeoPoint::new(0.0028, 0.0023)],
            crate::RouteOverlayPolicy::NoGo,
            5,
        ),
        slow,
    ]
}

/// The options a host would set by projecting [`grid_overlays`] itself.
fn grid_overlay_options(engine: &RoutingEngine, options: &mut crate::RouteOptions) {
    let project = |overlay: &crate::RouteOverlay| {
        engine.project(&crate::ProjectRequest {
            geometry_kind: overlay.geometry_kind,
            points: overlay.points.clone(),
            projection_distance_m: overlay.projection_distance_m,
        })
    };
    let [no_go, slow] = &grid_overlays()[..] else {
        unreachable!()
    };
    let blocked = project(no_go);
    assert!(!blocked.edge_ids.is_empty());
    options.blocked_edge_ids.extend(blocked.edge_ids);
    options.blocked_edge_ranges.extend(blocked.edge_ranges);
    let slowed = project(slow);
    assert!(!slowed.edge_ids.is_empty());
    for edge_id in &slowed.edge_ids {
        options.edge_cost_multipliers.insert(*edge_id, 4.0);
    }
    options
        .edge_cost_multiplier_ranges
        .extend(
            slowed
                .edge_ranges
                .iter()
                .map(|range| crate::RouteEdgeCostMultiplierRange {
                    edge_id: range.edge_id,
                    start_fraction: range.start_fraction,
                    end_fraction: range.end_fraction,
                    multiplier: 4.0,
                }),
        );
}

/// Overlays on matrix, isochrone and nearest requests: the same results as
/// the options a host gets by projecting them itself, and as routes with the
/// same overlays; windows and profiles leave them out as on a route.
#[test]
fn matrix_isochrone_and_nearest_overlays_apply_as_on_a_route() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let profile = MobilityProfile::Wheeled;
    let points = grid_points();

    let mut overlaid = crate::RouteMatrixRequest::new(points.clone(), points.clone(), profile);
    overlaid.options.max_correlation_distance_m = 60;
    let mut projected = overlaid.clone();
    overlaid.overlays = grid_overlays();
    grid_overlay_options(&compact, &mut projected.options);
    let actual = compact.matrix(overlaid.clone());
    assert_eq!(actual, compact.matrix(projected.clone()));
    let plain = matrix(&compact, points.clone(), points.clone(), profile);
    assert_ne!(actual.cells, plain.cells, "the overlays changed no cell");
    for cell in &actual.cells {
        let mut route = crate::RouteRequest::new(
            points[cell.source_index],
            points[cell.target_index],
            profile,
        );
        route.options.max_correlation_distance_m = 60;
        route.overlays = grid_overlays();
        let Ok(route) = compact.route(route) else {
            assert!(cell.cost.is_none(), "{cell:?}");
            continue;
        };
        if cell.source_index == cell.target_index {
            continue;
        }
        let cost = cell.cost.expect("a route, so a cell");
        assert!(
            (route.cost - cost).abs() <= 1e-3 * cost.max(1.0),
            "cell {}->{}: matrix {cost} vs route {}",
            cell.source_index,
            cell.target_index,
            route.cost
        );
    }

    // Edge ids left out: the same cells otherwise.
    let mut bare = overlaid.clone();
    bare.include_edge_ids = false;
    let bare = compact.matrix(bare);
    assert!(bare.cells.iter().all(|cell| cell.edge_ids.is_empty()));
    for (bare, full) in bare.cells.iter().zip(&actual.cells) {
        assert_eq!(
            *bare,
            crate::RouteMatrixCell {
                edge_ids: Vec::new(),
                ..full.clone()
            }
        );
    }

    // Overlays out of their window or for another profile do nothing.
    let mut expired = overlaid.clone();
    for overlay in &mut expired.overlays {
        overlay.valid_to_ms = Some(1_000);
    }
    expired.departure_at_ms = Some(2_000);
    assert_eq!(compact.matrix(expired).cells, plain.cells);
    let mut on_foot = overlaid.clone();
    for overlay in &mut on_foot.overlays {
        overlay.profiles = vec![MobilityProfile::OnFoot];
    }
    assert_eq!(compact.matrix(on_foot).cells, plain.cells);

    // Isochrones.
    let mut isochrone = grid_isochrone_request(profile, [20.0, 45.0, 90.0]);
    let mut projected_isochrone = isochrone.clone();
    grid_overlay_options(&compact, &mut projected_isochrone.options);
    isochrone.overlays = grid_overlays();
    let actual_isochrone = compact.isochrone(isochrone.clone()).unwrap();
    assert_eq!(
        actual_isochrone,
        compact.isochrone(projected_isochrone).unwrap()
    );
    assert_ne!(
        actual_isochrone.buckets,
        compact
            .isochrone(grid_isochrone_request(profile, [20.0, 45.0, 90.0]))
            .unwrap()
            .buckets
    );
    isochrone.include_edge_ids = false;
    let bare = compact.isochrone(isochrone).unwrap();
    for (bare, full) in bare.buckets.iter().zip(&actual_isochrone.buckets) {
        assert!(!full.edge_ids.is_empty());
        assert_eq!(
            *bare,
            crate::RouteIsochroneBucket {
                edge_ids: Vec::new(),
                ..full.clone()
            }
        );
    }

    // Nearest: the cheapest cells of the overlaid matrix.
    let targets = grid_lattice();
    for k in [1, 4] {
        let mut nearest = crate::NearestRequest::new(points[2], targets.clone(), k, profile);
        nearest.options.max_correlation_distance_m = 60;
        nearest.overlays = grid_overlays();
        let mut row = crate::RouteMatrixRequest::new(vec![points[2]], targets.clone(), profile);
        row.options = projected.options.clone();
        let row = compact.matrix(row);
        let mut expected = row
            .cells
            .iter()
            .filter_map(|cell| Some((cell.cost?, cell.target_index, cell.edge_ids.clone())))
            .collect::<Vec<_>>();
        expected.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        expected.truncate(k);
        let hits = compact.nearest(nearest.clone()).unwrap().hits;
        assert_eq!(
            hits.iter()
                .map(|hit| (hit.target_index, hit.edge_ids.clone()))
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|(_, target, edges)| (*target, edges.clone()))
                .collect::<Vec<_>>(),
            "k={k}"
        );
        nearest.include_edge_ids = false;
        let bare = compact.nearest(nearest).unwrap().hits;
        assert_eq!(bare.len(), hits.len());
        assert!(bare.iter().all(|hit| hit.edge_ids.is_empty()));
    }

    // Overlays are checked as a route's are.
    let mut invalid = overlaid;
    invalid.overlays[0].points.truncate(1);
    assert_eq!(
        invalid.validate(),
        Err(crate::RouteError::InvalidRequest {
            reason: "overlay geometry"
        })
    );
    let mut invalid_isochrone = grid_isochrone_request(profile, [20.0, 45.0, 90.0]);
    invalid_isochrone.overlays = invalid.overlays.clone();
    assert!(matches!(
        compact.isochrone(invalid_isochrone),
        Err(crate::RouteError::InvalidRequest { .. })
    ));
    let mut invalid_nearest = crate::NearestRequest::new(points[2], targets, 1, profile);
    invalid_nearest.overlays = invalid.overlays;
    assert!(matches!(
        compact.nearest(invalid_nearest),
        Err(crate::RouteError::InvalidRequest { .. })
    ));
}

/// Turn floors: each edge's alone is the one of the whole pass, no turn
/// costs less than the shares its two edges charge at their node, and some
/// turn is charged in full.
#[test]
fn turn_floors_are_shares_of_every_turn() {
    use wayfarer_package::turn_cost::{node_floors, turn_cost, turn_floor, turn_floors};
    let dir = tempdir().unwrap();
    let mut charged = 0usize;
    for (name, graph) in [
        ("grid", grid_graph()),
        ("costing", costing_grid_graph()),
        ("junction", junction_graph()),
        ("restricted", randomly_restricted_grid(7)),
    ] {
        let fixture = persist(&graph, &dir.path().join(format!("{name}.mrt")));
        let view = fixture.package.file.view();
        let floors = turn_floors(&view);
        assert_eq!(floors.len(), view.edge_count);
        for (edge, floor) in floors.iter().enumerate() {
            assert_eq!(
                *floor,
                turn_floor(&view, edge as u32),
                "{name}: edge {edge}"
            );
        }
        let out = |node: u32| view.first_out[node as usize]..view.first_out[node as usize + 1];
        // Along a path of three edges, the middle one's floor is at most
        // the turns onto and off it.
        for middle in 0..view.edge_count as u32 {
            let source = view.edge_source(middle as usize);
            let target = view.edge_target[middle as usize];
            for (before, _) in view.in_edges(source as usize) {
                for after in out(target) {
                    let turns = turn_cost(&view, before, middle) + turn_cost(&view, middle, after);
                    let floor = f64::from(floors[middle as usize]);
                    assert!(floor <= turns, "{name}: {before} {middle} {after}");
                    charged += usize::from(floor > 0.0 && floor > turns - 1e-3);
                }
            }
            let (into, _) = node_floors(&view, target);
            let (_, onto) = node_floors(&view, source);
            assert!(floors[middle as usize] <= into + onto);
        }
    }
    assert!(charged > 0);
}
