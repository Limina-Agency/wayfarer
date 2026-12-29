//! Non-default costing options (derived columns)

use super::*;

/// The grid with a cost-relevant attribute mix: every road class, surfaces,
/// tracktypes, smoothness, posted speeds, tolls, ferries, gates, access
/// restrictions, destination-only streets, fords, tunnels, route refs and
/// conditional access and speed tags, so every costing option changes some
/// edge's cost.
pub(super) fn costing_grid_graph() -> RoadGraph {
    let lat = [0.0, 0.0011, 0.0023, 0.0031, 0.0044];
    let lng = [0.0, 0.0017, 0.0029, 0.0042, 0.0051];
    let node = |row: usize, col: usize| 1_000 + (row * 10 + col) as i64;
    let mut builder = RoadGraphBuilder::new("compact-costing-grid");
    let mut segments = Vec::new();
    for row in 0..5 {
        for col in 0..5 {
            if col + 1 < 5 {
                segments.push(((row, col), (row, col + 1)));
            }
            if row + 1 < 5 {
                segments.push(((row, col), (row + 1, col)));
            }
        }
    }
    for (index, (a, b)) in segments.into_iter().enumerate() {
        let k = index + 1;
        let (road_type, highway) = [
            (RoadType::Residential, "residential"),
            (RoadType::Primary, "primary"),
            (RoadType::Track, "track"),
            (RoadType::Secondary, "secondary"),
            (RoadType::Residential, "residential"),
            (RoadType::Path, "path"),
            (RoadType::Tertiary, "tertiary"),
            (RoadType::Motorway, "motorway"),
            (RoadType::Track, "track"),
        ][k % 9];
        let mut way = way(
            k as i64,
            (lat[a.0], lng[a.1]),
            (lat[b.0], lng[b.1]),
            node(a.0, a.1),
            node(b.0, b.1),
            road_type,
            if k % 19 == 4 {
                DirectionalAccess::Forward
            } else {
                DirectionalAccess::Both
            },
        );
        way.highway = Some(highway.into());
        way.surface = [
            None,
            Some("asphalt"),
            Some("gravel"),
            Some("dirt"),
            Some("cobblestone"),
            Some("sand"),
            Some("mud"),
        ][k % 7]
            .map(Into::into);
        way.tracktype = match k % 5 {
            2 => Some("grade3".into()),
            4 => Some("grade1".into()),
            _ => None,
        };
        way.smoothness = match k % 6 {
            1 => Some("bad".into()),
            4 => Some("good".into()),
            5 => Some("horrible".into()),
            _ => None,
        };
        way.maxspeed = match k % 4 {
            0 => Some("50".into()),
            3 if k % 3 == 0 => Some("90".into()),
            _ => None,
        };
        way.is_toll = k % 13 == 5;
        way.has_gate = k % 10 == 7;
        way.is_ferry = k % 17 == 9;
        way.access_restricted = k % 9 == 8;
        way.is_access_restricted = k % 9 == 8;
        way.is_destination_only = k % 8 == 3;
        way.has_ford = k % 12 == 6;
        way.has_tunnel = k % 15 == 10;
        way.conditional_restrictions = match k % 14 {
            1 => vec!["access=no @ (Mo-Fr 07:00-09:00)".into()],
            8 => vec!["maxspeed=20 @ (22:00-06:00)".into()],
            _ => Vec::new(),
        };
        builder.push_way(way);
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    for index in (0..graph.shared_edge_infos.len()).step_by(3) {
        graph
            .shared_edge_infos
            .update(index, |attrs| attrs.route_refs = vec!["E77".into()]);
    }
    graph
}

pub(super) fn utc_ms(day: u32, hour: u32) -> i64 {
    chrono::NaiveDate::from_ymd_opt(2026, 10, day)
        .unwrap()
        .and_hms_opt(hour, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis()
}

/// One option set per costing option class.
pub(super) fn costing_option_sets() -> Vec<(&'static str, crate::RouteCostingOptions)> {
    use crate::{RouteCostingOptions as O, RouteSpeedPreference as S};
    let base = O::default();
    vec![
        ("default", base),
        (
            "avoid road classes",
            O {
                avoid_tracks: 0.7,
                avoid_paths: 0.5,
                avoid_motorways: 1.0,
                ..base
            },
        ),
        (
            "avoid flagged edges",
            O {
                avoid_tolls: 1.0,
                avoid_ferries: 0.5,
                avoid_gates: 1.0,
                avoid_access_restricted: 0.6,
                ..base
            },
        ),
        (
            "avoid destination-only",
            O {
                avoid_destination_only: 0.5,
                ..base
            },
        ),
        (
            "strict destination-only",
            O {
                avoid_destination_only: 1.0,
                ..base
            },
        ),
        (
            "no fords",
            O {
                allow_ford: false,
                ..base
            },
        ),
        (
            "prefer paved and route refs",
            O {
                prefer_paved: 1.0,
                prefer_known_route_refs: 0.8,
                ..base
            },
        ),
        (
            "emergency override",
            O {
                emergency_override_strength: 0.7,
                ..base
            },
        ),
        (
            "free-flow speeds",
            O {
                speed_preference: S::FreeFlow,
                ..base
            },
        ),
        (
            "constrained speeds",
            O {
                speed_preference: S::Constrained,
                ..base
            },
        ),
        (
            "road-type speeds",
            O {
                speed_preference: S::RoadTypeDefault,
                ..base
            },
        ),
        (
            "posted speeds",
            O {
                speed_preference: S::Posted,
                ..base
            },
        ),
        (
            "fixed speed",
            O {
                fixed_speed_kph: Some(20.0),
                ..base
            },
        ),
        (
            "top speed",
            O {
                top_speed_kph: Some(40.0),
                ..base
            },
        ),
        (
            "conditional access",
            O {
                conditional_restriction_eval_at_ms: Some(utc_ms(5, 8)),
                ..base
            },
        ),
        (
            "conditional speed",
            O {
                conditional_restriction_eval_at_ms: Some(utc_ms(5, 23)),
                ..base
            },
        ),
    ]
}

pub(super) const ALL_TEST_PROFILES: [MobilityProfile; 5] = [
    MobilityProfile::Wheeled,
    MobilityProfile::Tracked,
    MobilityProfile::Emergency,
    MobilityProfile::OnFoot,
    MobilityProfile::Legged,
];

pub(super) fn isochrone_limits(profile: MobilityProfile) -> [f64; 3] {
    match profile {
        MobilityProfile::OnFoot | MobilityProfile::Legged => [60.0, 150.0, 300.0],
        _ => [20.0, 45.0, 90.0],
    }
}

#[allow(deprecated)]
#[test]
fn derived_default_columns_equal_stored_columns() {
    let dir = tempdir().unwrap();
    let reader = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let graph = reader.package.clone();
    let view = graph.view();
    assert!(!view.conditional_edges.is_empty());
    for profile in [
        MobilityProfile::Default,
        MobilityProfile::Wheeled,
        MobilityProfile::OnFoot,
    ] {
        let stored = graph.request_column(profile, &Default::default(), true);
        assert!(matches!(stored, columns::ColumnHandle::Stored { .. }));
        let derived = columns::derive_column(
            &view,
            columns::ColumnKey {
                profile,
                costing: crate::RouteCostingOptions::default(),
                allow_destination_only: true,
                sar: None,
            },
            graph.file().column_for(profile),
        );
        let derived = columns::ColumnHandle::Derived(Arc::new(derived));
        let (stored, derived) = (stored.column(&view), derived.column(&view));
        let bits = |values: &[f32]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(stored.cost), bits(derived.cost), "{profile:?}");
        for edge in 0..view.edge_count {
            assert_eq!(
                stored.duration.get(edge).to_bits(),
                derived.duration.get(edge).to_bits(),
                "{profile:?} edge {edge}"
            );
        }
        // Same costs, same factor.
        assert_eq!(stored.heuristic_cost_per_m, derived.heuristic_cost_per_m);
    }
}

/// A column under penalty options (the avoid options, `prefer_paved`,
/// `prefer_known_route_refs`, `allow_ford`) is not scanned: it is costed a
/// page at a time as it is read, to the same bits as costing every edge,
/// and its potential and straight-line factors from the costing algebra
/// bound every edge it can use, no tighter than a scan's.
#[test]
fn penalty_option_columns_are_paged_and_read_as_costed_ones() {
    let dir = tempdir().unwrap();
    let reader = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let graph = reader.package.clone();
    let view = graph.view();
    let defaults = crate::RouteCostingOptions::default();
    let option_sets = [
        crate::RouteCostingOptions {
            avoid_motorways: 1.0,
            ..defaults
        },
        crate::RouteCostingOptions {
            avoid_tolls: 0.5,
            avoid_ferries: 1.0,
            avoid_gates: 0.3,
            avoid_tracks: 0.7,
            avoid_paths: 0.2,
            ..defaults
        },
        crate::RouteCostingOptions {
            prefer_paved: 1.0,
            avoid_access_restricted: 1.0,
            ..defaults
        },
        crate::RouteCostingOptions {
            prefer_known_route_refs: 0.2,
            allow_ford: false,
            avoid_destination_only: 0.6,
            ..defaults
        },
        // 0.75: below the stored column's useful bound, so its own metric's
        // potentials bound it, after a scan.
        crate::RouteCostingOptions {
            prefer_known_route_refs: 1.0,
            ..defaults
        },
        // A speed option: no algebra, scanned.
        crate::RouteCostingOptions {
            top_speed_kph: Some(40.0),
            ..defaults
        },
    ];
    let mut paged = 0;
    let mut seen = std::collections::HashSet::new();
    for profile in ALL_TEST_PROFILES {
        for (index, costing) in option_sets.iter().enumerate() {
            for allow_destination_only in [true, false] {
                let context = format!("{profile:?} options {index} {allow_destination_only}");
                let columns::ColumnHandle::Derived(derived) =
                    graph.request_column(profile, costing, allow_destination_only)
                else {
                    panic!("{context}: not derived");
                };
                let expect_paged = columns::least_cost_ratio(&costing.normalized())
                    .is_some_and(|ratio| ratio >= 0.9)
                    && graph.file().column_for(profile).is_some()
                    && graph.file().column_for(profile)
                        == graph.file().column_for(columns::bound_profile(profile));
                assert_eq!(derived.is_paged(), expect_paged, "{context}");
                let fresh = seen.insert((
                    format!("{:?}", columns::canonical(profile)),
                    index,
                    allow_destination_only,
                ));
                if expect_paged && fresh {
                    // The page table alone: no page of 8 KiB yet.
                    assert!(
                        derived.value_bytes() < 8 << 10,
                        "{context}: costed before read"
                    );
                }
                let scanned = columns::derive_column(
                    &view,
                    columns::ColumnKey {
                        profile: columns::canonical(profile),
                        costing: costing.normalized(),
                        allow_destination_only,
                        sar: None,
                    },
                    graph.file().column_for(columns::bound_profile(profile)),
                );
                let handle = columns::ColumnHandle::Derived(derived.clone());
                let scanned = columns::ColumnHandle::Derived(Arc::new(scanned));
                let (column, scanned) = (handle.column(&view), scanned.column(&view));
                for edge in 0..view.edge_count as u32 {
                    assert_eq!(
                        column.cost(edge).to_bits(),
                        scanned.cost(edge).to_bits(),
                        "{context}"
                    );
                    assert_eq!(
                        column.duration(edge).to_bits(),
                        scanned.duration(edge).to_bits(),
                        "{context}"
                    );
                }
                if !expect_paged {
                    continue;
                }
                paged += 1;
                let Some((columns::PotentialBase::Stored(stored), factor)) = column.potential
                else {
                    panic!("{context}: no stored bound");
                };
                let Some((_, scanned_factor)) = scanned.potential else {
                    panic!("{context}: the scan found no bound");
                };
                assert!(
                    factor <= scanned_factor * (1.0 + 1e-6),
                    "{context}: {factor} > {scanned_factor}"
                );
                for edge in 0..view.edge_count {
                    let cost = column.cost(edge as u32);
                    if cost.is_finite() {
                        let base = view.edge_cost[stored * view.edge_count + edge];
                        assert!(base.is_finite(), "{context}: opens edge {edge}");
                        assert!(
                            f64::from(cost) >= factor * f64::from(base),
                            "{context}: edge {edge}"
                        );
                    }
                }
                assert!(
                    column.heuristic_cost_per_m <= scanned.heuristic_cost_per_m,
                    "{context}"
                );
                assert!(
                    handle.piece_kinds(&view).is_some()
                        == view.piece_kinds.column(stored).is_some()
                );
            }
        }
    }
    assert!(paged > 10, "{paged}");
}

/// The memory budget bounds what a package keeps between requests: over
/// it, a search's end drops pooled search pages, derived columns, own
/// metrics and walked pockets; requests still route, to the same results.
#[test]
fn the_memory_budget_bounds_what_is_kept() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("grid.mrt");
    persist(&grid_with_private_block(), &path);
    let open = || {
        Arc::new(
            RoutingPackage::open_with_profile(&path, RoutePackageMemoryProfile::Mobile).unwrap(),
        )
    };
    let package = open();
    assert_eq!(package.memory_budget(), Some(64 << 20));
    let engine = RoutingEngine::from_package(package.clone());
    let avoid = |request: &mut LegRequest| request.options.costing.avoid_tolls = 1.0;
    let routes = |engine: &RoutingEngine| {
        let mut costs = Vec::new();
        for origin in grid_points() {
            for destination in grid_points() {
                for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
                    costs.push(route(engine, origin, destination, profile, avoid).map(|r| r.cost));
                    costs.push(route(engine, origin, destination, profile, |_| {}).map(|r| r.cost));
                }
            }
        }
        costs
    };
    let expected = routes(&engine);
    let kept = package.memory_stats();
    assert!(kept.derived_column_bytes > 0, "{kept:?}");
    assert!(kept.search_state_bytes > 0, "{kept:?}");
    assert_eq!(
        kept.total_bytes,
        kept.budgeted_bytes + kept.potential_bytes,
        "{kept:?}"
    );
    assert_eq!(
        kept.budgeted_bytes,
        kept.search_state_bytes
            + kept.derived_column_bytes
            + kept.own_metric_bytes
            + kept.pocket_bytes
    );
    // Nothing kept: dropped at once, and again at the end of each search.
    package.set_memory_budget(Some(0));
    assert_eq!(
        package.memory_stats().budgeted_bytes,
        0,
        "{:?}",
        package.memory_stats()
    );
    assert_eq!(routes(&engine), expected);
    let after = package.memory_stats();
    assert_eq!(after.budgeted_bytes, 0, "{after:?}");
    assert_eq!(after.budget_bytes, Some(0));
    // Unbounded keeps them again.
    package.set_memory_budget(None);
    assert_eq!(routes(&engine), expected);
    assert!(package.memory_stats().derived_column_bytes > 0);
    // A fresh package with a budget routes the same.
    let fresh = open();
    fresh.set_memory_budget(Some(1 << 10));
    assert_eq!(
        routes(&RoutingEngine::from_package(fresh.clone())),
        expected
    );
    assert!(fresh.memory_stats().budgeted_bytes <= 1 << 10);
}

/// A strict column (destination-only edges unusable) under default options
/// is its stored column with the destination-only edges masked: the same
/// bits as costing every edge again, and the same factor and potentials.
#[test]
fn strict_default_columns_mask_the_stored_columns() {
    let dir = tempdir().unwrap();
    let reader = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let graph = reader.package.clone();
    let view = graph.view();
    let mut masked = 0;
    for profile in ALL_TEST_PROFILES {
        let strict = graph.request_column(profile, &Default::default(), false);
        let columns::ColumnHandle::Derived(strict) = strict else {
            panic!("{profile:?}: a strict column is derived");
        };
        let costed = columns::derive_column(
            &view,
            columns::ColumnKey {
                profile: columns::canonical(profile),
                costing: crate::RouteCostingOptions::default().normalized(),
                allow_destination_only: false,
                sar: None,
            },
            graph.file().column_for(columns::bound_profile(profile)),
        );
        let costed = columns::ColumnHandle::Derived(Arc::new(costed));
        let strict = columns::ColumnHandle::Derived(strict);
        let (strict, costed) = (strict.column(&view), costed.column(&view));
        // Read through the column, as the searches do: the strict column is
        // the stored one with its destination-only edges blocked.
        if graph.file().column_for(profile).is_some() {
            assert!(strict.blocked.is_some(), "{profile:?}: masked, not copied");
        }
        let bits = |values: &dyn Fn(u32) -> f32| {
            (0..view.edge_count as u32)
                .map(|edge| values(edge).to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            bits(&|edge| strict.cost(edge)),
            bits(&|edge| costed.cost(edge)),
            "{profile:?}"
        );
        assert_eq!(
            bits(&|edge| strict.duration(edge)),
            bits(&|edge| costed.duration(edge)),
            "{profile:?}"
        );
        assert_eq!(
            strict.heuristic_cost_per_m.to_bits(),
            costed.heuristic_cost_per_m.to_bits(),
            "{profile:?}"
        );
        assert_eq!(
            format!("{:?}", strict.potential),
            format!("{:?}", costed.potential),
            "{profile:?}"
        );
        if let Some(column) = graph.file().column_for(profile) {
            let stored = &view.edge_cost[column * view.edge_count..(column + 1) * view.edge_count];
            masked += stored
                .iter()
                .enumerate()
                .filter(|(edge, stored)| {
                    stored.is_finite() && !strict.cost(*edge as u32).is_finite()
                })
                .count();
        }
    }
    assert!(masked > 0, "the fixture has destination-only edges");
}

#[test]
fn package_routes_match_reference_routes_for_every_costing_option_class() {
    let dir = tempdir().unwrap();
    let reader = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let (oracle, compact) = engines(&reader);
    let points = grid_points();
    for (name, costing) in costing_option_sets() {
        let mut found = 0;
        let mut differs_from_default = false;
        for profile in ALL_TEST_PROFILES {
            for origin in &points {
                for destination in &points {
                    if origin == destination {
                        continue;
                    }
                    let context = format!("{name} {profile:?} {origin:?} -> {destination:?}");
                    let configure = |request: &mut LegRequest| request.options.costing = costing;
                    let expected = route(&oracle, *origin, *destination, profile, configure);
                    let actual = route(&compact, *origin, *destination, profile, configure);
                    assert_eq!(expected.is_some(), actual.is_some(), "{context}");
                    let (Some(expected), Some(actual)) = (expected, actual) else {
                        continue;
                    };
                    found += 1;
                    assert!(
                        (expected.cost - actual.cost).abs() <= 1e-4 * expected.cost.max(1.0),
                        "{context}: reference {} vs compact {}",
                        expected.cost,
                        actual.cost
                    );
                    assert!(
                        (expected.duration_s - actual.duration_s).abs()
                            <= 1e-4 * expected.duration_s.max(1.0),
                        "{context}: reference {}s vs compact {}s",
                        expected.duration_s,
                        actual.duration_s
                    );
                    if name != "default" && !differs_from_default {
                        let plain = route(&compact, *origin, *destination, profile, |_| {});
                        differs_from_default = plain.is_none_or(|plain| plain.cost != actual.cost);
                    }
                }
            }
        }
        assert!(found > 50, "{name}: only {found} routes");
        assert!(
            name == "default" || differs_from_default,
            "{name}: the options changed no route"
        );
    }
}

#[test]
fn package_matrices_match_reference_matrices_for_every_costing_option_class() {
    let dir = tempdir().unwrap();
    let reader = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let (oracle, compact) = engines(&reader);
    for (name, costing) in costing_option_sets() {
        for profile in ALL_TEST_PROFILES {
            for (sources, targets) in [
                (grid_points(), grid_points()),
                (grid_points()[..2].to_vec(), many_grid_targets()),
            ] {
                let mut request = crate::RouteMatrixRequest::new(sources, targets, profile);
                request.options.max_correlation_distance_m = 60;
                request.options.costing = costing;
                let expected = oracle.matrix(request.clone());
                let actual = compact.matrix(request);
                assert_matrix_parity(&expected, &actual);
                assert!(
                    actual.cells.iter().any(|cell| cell.cost.is_some()),
                    "{name} {profile:?}"
                );
            }
        }
    }
}

#[test]
fn package_isochrones_match_reference_isochrones_for_every_costing_option_class() {
    let dir = tempdir().unwrap();
    let reader = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let (oracle, compact) = engines(&reader);
    for (name, costing) in costing_option_sets() {
        let mut reached = 0;
        for profile in ALL_TEST_PROFILES {
            for origin in grid_points() {
                let mut request = grid_isochrone_request(profile, isochrone_limits(profile));
                request.origin = origin;
                request.options.costing = costing;
                let (Ok(expected), Ok(actual)) = (
                    oracle.isochrone(request.clone()),
                    compact.isochrone(request),
                ) else {
                    continue;
                };
                assert_isochrone_parity(
                    &expected,
                    &actual,
                    &format!("{name} {profile:?} {origin:?}"),
                );
                reached += actual
                    .buckets
                    .iter()
                    .map(|bucket| bucket.edge_ids.len())
                    .sum::<usize>();
            }
        }
        assert!(reached > 100, "{name}: {reached} reached edges");
    }
}

#[allow(deprecated)]
#[test]
fn derived_columns_are_cached_per_option_set() {
    let dir = tempdir().unwrap();
    let reader = persist(&costing_grid_graph(), &dir.path().join("costing.mrt"));
    let graph = reader.package.clone();
    let options = crate::RouteCostingOptions {
        avoid_motorways: 0.5,
        ..Default::default()
    };
    let column = |profile, options: &crate::RouteCostingOptions| match graph
        .request_column(profile, options, true)
    {
        columns::ColumnHandle::Derived(column) => column,
        _ => panic!("expected a derived column"),
    };
    let first = column(MobilityProfile::Wheeled, &options);
    // Same normalized options and an equivalent profile share the column.
    assert!(Arc::ptr_eq(
        &first,
        &column(MobilityProfile::Default, &options)
    ));
    let unnormalized = crate::RouteCostingOptions {
        avoid_motorways: 0.5,
        avoid_tolls: -3.0,
        ..Default::default()
    };
    assert!(Arc::ptr_eq(
        &first,
        &column(MobilityProfile::Wheeled, &unnormalized)
    ));
    // A different policy does not.
    assert!(!Arc::ptr_eq(
        &first,
        &column(MobilityProfile::OnFoot, &options)
    ));
    // Profiles without a stored column derive one even for default options.
    let tracked = column(MobilityProfile::Tracked, &Default::default());
    assert!(Arc::ptr_eq(
        &tracked,
        &column(MobilityProfile::Tracked, &Default::default())
    ));
    // The cache is bounded: old entries are evicted.
    for step in 1..=12 {
        let options = crate::RouteCostingOptions {
            avoid_tracks: 0.05 * f64::from(step),
            ..Default::default()
        };
        column(MobilityProfile::OnFoot, &options);
    }
    assert!(!Arc::ptr_eq(
        &first,
        &column(MobilityProfile::Wheeled, &options)
    ));
}
