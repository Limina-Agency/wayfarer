//! Slope-aware walking on packages with elevation: the walking columns, and
//! every search on them against the reference oracle.

use wayfarer_package::AttributeGroups;
use wayfarer_package::elevation::SegmentElevation;
use wayfarer_terrain::lattice::{BLOCK_POSTS, BlockId, Spacing};
use wayfarer_terrain::terrain::Terrain;

use super::derived_columns::{costing_grid_graph, costing_option_sets};
use super::walks::{assert_profile_walks_match_per_edge, piece_graph, piece_points};
use super::*;

const WALKERS: [MobilityProfile; 2] = [MobilityProfile::OnFoot, MobilityProfile::Legged];

/// Hills around (0, 0), where the test graphs lie: about 600 m from crest to
/// crest, with grades to about 35 %.
fn hills() -> Terrain {
    let blocks = (-2..3)
        .flat_map(|bi| (-2..3).map(move |bj| BlockId { bi, bj }))
        .collect::<Vec<_>>();
    let mut dm = Vec::new();
    for block in &blocks {
        for post in 0..BLOCK_POSTS {
            let row = (block.i0() + (post / 64) as i64) as f64;
            let col = (block.j0() + (post % 64) as i64) as f64;
            dm.push((10_000.0 + 220.0 * (row / 3.1).sin() + 220.0 * (col / 2.9).cos()) as i32);
        }
    }
    let count = dm.len();
    let zeros = vec![0; count];
    Terrain::new(
        Spacing::new(120).unwrap(),
        blocks,
        dm,
        zeros.clone(),
        zeros.clone(),
        zeros.clone(),
        vec![0; count],
    )
    .unwrap()
    .with_sources("DEM: synthetic hills")
    .unwrap()
}

/// A format 3 package of `graph` at `path` with heights from [`hills`].
fn write_on_hills(graph: &RoadGraph, path: &Path, cch_order: bool) -> Fixture {
    let terrain = path.with_extension("wtr");
    std::fs::write(&terrain, hills().write()).unwrap();
    let options = PackageBuildOptions {
        attribute_groups: AttributeGroups::ELEVATION,
        terrain: Some(terrain),
        cch_order,
        ..PackageBuildOptions::default()
    };
    let fixture = persist_with(graph, path, &options);
    assert!(fixture.package.has_elevation());
    fixture
}

/// [`persist`] with heights from [`hills`]. Elevation needs format 3, which
/// numbers nodes by CCH rank where it has the order; without it, a graph
/// already in package order keeps its ids, by which the reference names
/// elements. The fixture's graph is `graph` so renumbered.
fn persist_on_hills(graph: &RoadGraph, path: &Path) -> Fixture {
    let mut graph = graph.clone();
    wayfarer_compiler::package_build::renumber_in_package_order(&mut graph).unwrap();
    write_on_hills(&graph, path, false)
}

/// An engine over the fixture's graph as a compile writes it: with the CCH
/// order (its own ids) and the turn potentials of the walking profiles.
fn cch_engine_on_hills(fixture: &Fixture, path: &Path) -> RoutingEngine {
    let package = write_on_hills(&fixture.graph, path, true).package;
    package.prepare_turn_potentials(&WALKERS).unwrap();
    RoutingEngine::from_package(package)
}

/// Under default options a walking column on a package with elevation is the
/// stored flat one with slopes on it: costed a page at a time, to the same
/// bits as costing every edge, never below the stored column, which bounds it
/// unscaled; and vehicles keep their stored column.
#[test]
fn walking_columns_add_slopes_to_the_stored_ones() {
    let dir = tempdir().unwrap();
    let hilly = persist_on_hills(&costing_grid_graph(), &dir.path().join("hills.mrt"));
    let options = PackageBuildOptions {
        cch_order: false,
        ..PackageBuildOptions::default()
    };
    let flat = persist_with(&hilly.graph, &dir.path().join("flat.mrt"), &options).package;
    let hilly = hilly.package;
    let (view, flat_view) = (hilly.view(), flat.view());
    let bits = |values: &[f32]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    // Heights are sampled after the columns are costed: they are the same.
    assert_eq!(bits(view.edge_cost), bits(flat_view.edge_cost));
    for column in 0..hilly.file().counts().column_count {
        let (sloped, flat) = (
            view.edge_durations(column),
            flat_view.edge_durations(column),
        );
        assert!(
            (0..view.edge_count).all(|edge| sloped.get(edge).to_bits() == flat.get(edge).to_bits())
        );
    }
    assert!(matches!(
        hilly.request_column(MobilityProfile::Wheeled, &Default::default(), true),
        columns::ColumnHandle::Stored { .. }
    ));
    for profile in WALKERS {
        for allow_destination_only in [true, false] {
            let context = format!("{profile:?} {allow_destination_only}");
            let handle = hilly.request_column(profile, &Default::default(), allow_destination_only);
            let columns::ColumnHandle::Derived(derived) = &handle else {
                panic!("{context}: the stored column is flat");
            };
            let own = hilly.file().column_for(profile);
            assert_eq!(derived.is_paged(), own.is_some(), "{context}");
            let scanned = columns::ColumnHandle::Derived(Arc::new(columns::derive_column(
                &view,
                columns::ColumnKey {
                    profile: columns::canonical(profile),
                    costing: crate::RouteCostingOptions::default().normalized(),
                    allow_destination_only,
                    sar: None,
                },
                hilly.file().column_for(columns::bound_profile(profile)),
            )));
            let flat = flat.request_column(profile, &Default::default(), allow_destination_only);
            let (column, scanned, flat) = (
                handle.column(&view),
                scanned.column(&view),
                flat.column(&flat_view),
            );
            let (mut slower, mut steepest) = (0, 1.0_f32);
            for edge in 0..view.edge_count as u32 {
                assert_eq!(
                    [column.cost(edge), column.duration(edge)].map(f32::to_bits),
                    [scanned.cost(edge), scanned.duration(edge)].map(f32::to_bits),
                    "{context}: edge {edge}"
                );
                assert_eq!(column.cost(edge).is_finite(), flat.cost(edge).is_finite());
                if !column.cost(edge).is_finite() {
                    continue;
                }
                assert!(column.cost(edge) >= flat.cost(edge), "{context}: {edge}");
                assert!(column.duration(edge) >= flat.duration(edge), "{context}");
                slower += usize::from(column.duration(edge) > flat.duration(edge));
                steepest = steepest.max(column.duration(edge) / flat.duration(edge));
            }
            assert!(
                slower > 20 && steepest > 1.3,
                "{context}: {slower} {steepest}"
            );
            if own.is_some() && allow_destination_only {
                assert_eq!(handle.bounding_stored_column(), own, "{context}");
                assert_eq!(column.heuristic_cost_per_m, flat.heuristic_cost_per_m);
            }
        }
    }
}

/// Walks on a package with the CCH order are bounded with slopes: by the
/// costs of the slope-aware column, and the stored arcs give the least costs
/// that customizing them does.
#[test]
fn walks_are_bounded_with_slopes() {
    use wayfarer_costing::slopes::{WALKING_SLOPE_REVISION, WalkingCosts};
    let dir = tempdir().unwrap();
    let graph = persist_on_hills(&costing_grid_graph(), &dir.path().join("hills.mrt")).graph;
    let package = write_on_hills(&graph, &dir.path().join("cch.mrt"), true).package;
    let view = package.view();
    assert!(cch::CchPotentials::bounds_slopes(&view));
    let foot = view.profiles.column(MobilityProfile::OnFoot).unwrap();
    assert!(
        view.stored_slope_arcs(foot, WALKING_SLOPE_REVISION)
            .is_some()
    );
    let potentials = view.cch.unwrap();
    let topology = potentials.topology(&view).unwrap();
    let profile = MobilityProfile::OnFoot;
    for (options, costing) in costing_option_sets() {
        for allow_destination_only in [true, false] {
            let context = format!("{options} {allow_destination_only}");
            let handle = package.request_column(profile, &costing, allow_destination_only);
            let column = handle.column(&view);
            let Some((columns::PotentialBase::Slopes(bound), factor)) = column.potential else {
                // Options that lower costs far below the default ones.
                assert_ne!(costing, Default::default(), "{context}");
                continue;
            };
            assert_eq!(bound, profile, "{context}");
            let base = WalkingCosts::new(&view, bound);
            let mut tight = 0;
            for edge in 0..view.edge_count as u32 {
                let (cost, base) = (f64::from(column.cost(edge)), f64::from(base.cost(edge)));
                assert!(cost >= factor * base, "{context}: edge {edge}");
                tight += usize::from(cost.is_finite() && cost <= base * (1.0 + 1e-5));
            }
            if costing == Default::default() {
                assert!(tight > 20, "{context}: {tight}");
            }
        }
    }
    let metric = potentials.slope_metric(&view, profile).unwrap();
    let built = topology.customize(&view, &WalkingCosts::new(&view, profile).all());
    for node in 0..view.node_count as u32 {
        for reversed in [false, true] {
            let bits = |metric: &cch::CchMetric| {
                let costs = metric.one_to_all(node, reversed);
                costs.into_iter().map(f32::to_bits).collect::<Vec<_>>()
            };
            assert_eq!(bits(metric), bits(&built), "node {node}");
        }
    }
}

/// The way a walker goes matters: an edge that climbs takes another time
/// than its twin, which descends.
#[test]
fn a_climb_and_its_descent_take_different_times() {
    let dir = tempdir().unwrap();
    let hilly = persist_on_hills(&grid_graph(), &dir.path().join("hills.mrt"));
    let package = &hilly.package;
    let view = package.view();
    let handle = package.request_column(MobilityProfile::OnFoot, &Default::default(), true);
    let column = handle.column(&view);
    let mut compared = 0;
    for edge in 0..view.edge_count {
        let elevation: SegmentElevation = view.edge_elevation(edge).unwrap();
        // One long climb, with next to no descent on the way.
        if elevation.climb_dm < 100 || elevation.descent_dm > 10 {
            continue;
        }
        let Some(twin) = (0..view.edge_count).find(|other| {
            view.edge_shared_info[*other] == view.edge_shared_info[edge] && *other != edge
        }) else {
            continue;
        };
        let (up, down) = (column.duration(edge as u32), column.duration(twin as u32));
        assert!(up > down, "edge {edge}: {up} s up, {down} s down");
        compared += 1;
    }
    assert!(compared > 5, "{compared}");
}

/// Routes through chains and dead-end trees walked whole match the per-edge
/// search and the reference.
#[test]
fn walks_through_pieces_match_on_hills() {
    let dir = tempdir().unwrap();
    let reader = persist_on_hills(
        &piece_graph(false, &[13, 21]),
        &dir.path().join("pieces.mrt"),
    );
    for costing in [
        crate::RouteCostingOptions::default(),
        crate::RouteCostingOptions {
            prefer_paved: 0.5,
            avoid_gates: 1.0,
            ..Default::default()
        },
    ] {
        let (found, walked) =
            assert_profile_walks_match_per_edge(&reader, &piece_points(), &WALKERS, |request| {
                request.options.costing = costing;
            });
        assert!(found > 200 && walked > 0, "{found} routes, {walked} walked");
    }
}

/// Routes, matrices in every mode and isochrones both ways on a package with
/// elevation match the reference for every costing option class, with the
/// strict destination-only pass and its pockets, and with edges blocked,
/// avoided, repriced and discounted.
#[test]
fn every_search_matches_the_reference_on_hills() {
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let mut cases = costing_option_sets()
        .into_iter()
        .map(|(name, costing)| (name, costing, false))
        .collect::<Vec<_>>();
    cases.push(("per-edge options", Default::default(), true));
    for (graph, name, cases) in [
        (costing_grid_graph(), "costing", &cases[..]),
        (grid_with_private_block(), "private", &cases[..1]),
    ] {
        let path = dir.path().join(name).with_extension("mrt");
        let reader = persist_on_hills(&graph, &path);
        let (oracle, compact) = engines(&reader);
        // Routes bounded by CCH potentials, and matrices answered from the
        // turn CCH, whose metric is customized from the slope-aware column.
        let turns = cch_engine_on_hills(&reader, &path.with_extension("cch.mrt"));
        for ((option_set, costing, per_edge), profile) in cases
            .iter()
            .flat_map(|case| WALKERS.map(|profile| (case, profile)))
        {
            let context = format!("{name} {option_set} {profile:?}");
            let configure = |options: &mut crate::RouteOptions| {
                options.max_correlation_distance_m = 60;
                options.costing = *costing;
                if *per_edge {
                    apply_per_edge_options(&reader.graph, options);
                }
            };
            let mut request = crate::RouteMatrixRequest::new(grid_points(), grid_points(), profile);
            configure(&mut request.options);
            let expected = oracle.matrix(request.clone());
            for mode in [None, Some(MatrixMode::Pairwise), Some(MatrixMode::Rows)] {
                test_mode::set(mode);
                let actual = compact.matrix(request.clone());
                test_mode::set(None);
                assert_matrix_parity(&expected, &actual);
            }
            if !per_edge {
                let mut request = request.clone();
                request.include_edge_ids = false;
                test_mode::set_turns(Some(true));
                let actual = turns.matrix(request);
                test_mode::set_turns(None);
                assert_matrix_parity(&expected, &actual);
            }
            let mut found = 0;
            for cell in &expected.cells {
                let (from, to) = (
                    grid_points()[cell.source_index],
                    grid_points()[cell.target_index],
                );
                if from == to {
                    continue;
                }
                let configure = |request: &mut LegRequest| configure(&mut request.options);
                let reference = route(&oracle, from, to, profile, configure);
                for (engine, own_ids) in [(&compact, true), (&turns, false)] {
                    if *per_edge && !own_ids {
                        continue;
                    }
                    let actual = route(engine, from, to, profile, configure);
                    assert_eq!(reference.is_some(), actual.is_some(), "{context}");
                    let (Some(reference), Some(actual)) = (&reference, actual) else {
                        continue;
                    };
                    found += 1;
                    for (expected, actual) in [
                        (reference.cost, actual.cost),
                        (reference.duration_s, actual.duration_s),
                    ] {
                        assert!(
                            (expected - actual).abs() <= 1e-3 * expected.max(1.0),
                            "{context} {from:?} -> {to:?}: {expected} vs {actual}"
                        );
                    }
                }
            }
            assert!(found > 20, "{context}: {found} routes");
            for direction in [
                crate::RouteIsochroneDirection::Forward,
                crate::RouteIsochroneDirection::Reverse,
            ] {
                for origin in grid_points() {
                    let mut request = grid_isochrone_request(profile, isochrone_limits(profile));
                    request.origin = origin;
                    request.direction = direction;
                    configure(&mut request.options);
                    let context = format!("{context} {direction:?} {origin:?}");
                    match (
                        oracle.isochrone(request.clone()),
                        compact.isochrone(request),
                    ) {
                        (Ok(expected), Ok(actual)) => {
                            assert_isochrone_parity(&expected, &actual, &context);
                        }
                        (expected, actual) => {
                            assert_eq!(expected.is_ok(), actual.is_ok(), "{context}");
                        }
                    }
                }
            }
        }
    }
}
