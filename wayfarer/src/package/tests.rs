//! Routing packages: format integrity, and parity of their searches with the
//! reference oracle (`crate::reference`, plain Dijkstra over the road graph's
//! own records) on small synthetic graphs.

use std::path::Path;
use std::sync::Arc;

use tempfile::tempdir;
use wayfarer_package::{DirectionalAccess, MobilityMode, OsmMode, RoadType, TrafficControl};
use wayfarer_road_graph::{
    ResolvedEdgeRestriction, RoadGraph, RoadGraphBuilder, RoadGraphQualityManifest, RoutableWay,
    TrafficControlDirection, TrafficControlPoint, build_road_graph_manifest_with_quality,
    enhance_road_graph, inspect_road_graph_container, serialize_road_graph,
};

use super::*;
use crate::graph_access::GraphAccess;
use crate::graph_access::RouteGraphIndex;
use crate::graph_view::PackageGraphView;
use crate::reference::ReferenceEngine;
use crate::test_support::PackageBuildOptions;
use crate::types::MobilityProfile;
use crate::{GeoPoint, LegRequest, LegResult, RoutingEngine};

mod access_legs;
mod area_isochrone;
mod auto_legs;
mod column_walks;
mod concurrency;
mod derived_columns;
mod large_matrix;
mod overlay_walks;
mod overlays;
mod reverse_isochrone;
mod sar_stage0;
mod sar_stage1;
mod sar_stage2;
mod search_core_fixes;
mod walking_slopes;
mod walks;

use derived_columns::{ALL_TEST_PROFILES, isochrone_limits};
use overlays::edge_connector;
use sar_stage1::sar_option;

fn way(
    osm_way_id: i64,
    a: (f64, f64),
    b: (f64, f64),
    node_a: i64,
    node_b: i64,
    road_type: RoadType,
    directional_access: DirectionalAccess,
) -> RoutableWay {
    let highway = match road_type {
        RoadType::Primary => "primary",
        RoadType::Secondary => "secondary",
        RoadType::Path => "footway",
        _ => "residential",
    };
    RoutableWay {
        osm_way_id,
        points: vec![a, b],
        source_node_ids: vec![Some(node_a), Some(node_b)],
        road_type,
        directional_access,
        highway: Some(highway.into()),
        ..Default::default()
    }
}

/// Irregular 5x5 grid with mixed classes, a one-way street and a footway, so
/// equal-cost ties are rare and both profiles see different networks.
fn grid_graph() -> RoadGraph {
    grid_graph_with_controls(Vec::new())
}

const GRID_LAT: [f64; 5] = [0.0, 0.0011, 0.0023, 0.0031, 0.0044];
const GRID_LNG: [f64; 5] = [0.0, 0.0017, 0.0029, 0.0042, 0.0051];

/// [`grid_graph`] with traffic controls at grid nodes.
fn grid_graph_with_controls(controls: Vec<TrafficControlPoint>) -> RoadGraph {
    grid_graph_with(controls, |_, _, _| {})
}

/// [`grid_graph_with_controls`], each way edited by `edit` with its end
/// nodes' `(row, col)`.
fn grid_graph_with(
    controls: Vec<TrafficControlPoint>,
    edit: impl Fn(&mut RoutableWay, (usize, usize), (usize, usize)),
) -> RoadGraph {
    let (lat, lng) = (GRID_LAT, GRID_LNG);
    let node = |row: usize, col: usize| 1_000 + (row * 10 + col) as i64;
    let mut builder = RoadGraphBuilder::new("compact-grid");
    builder.set_traffic_control_points(controls);
    let mut way_id = 1;
    for row in 0..5 {
        for col in 0..5 {
            if col + 1 < 5 {
                let road_type = if row == 2 {
                    RoadType::Primary
                } else {
                    RoadType::Residential
                };
                let access = if row == 3 && col == 1 {
                    DirectionalAccess::Forward
                } else {
                    DirectionalAccess::Both
                };
                let mut horizontal = way(
                    way_id,
                    (lat[row], lng[col]),
                    (lat[row], lng[col + 1]),
                    node(row, col),
                    node(row, col + 1),
                    road_type,
                    access,
                );
                edit(&mut horizontal, (row, col), (row, col + 1));
                builder.push_way(horizontal);
                way_id += 1;
            }
            if row + 1 < 5 {
                let road_type = if col == 3 && row == 1 {
                    RoadType::Path
                } else if col == 2 {
                    RoadType::Secondary
                } else {
                    RoadType::Residential
                };
                let mut vertical = way(
                    way_id,
                    (lat[row], lng[col]),
                    (lat[row + 1], lng[col]),
                    node(row, col),
                    node(row + 1, col),
                    road_type,
                    DirectionalAccess::Both,
                );
                edit(&mut vertical, (row, col), (row + 1, col));
                builder.push_way(vertical);
                way_id += 1;
            }
        }
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

/// T junction W-J-E with branch J-N and a detour E-NE-N.
fn junction_graph() -> RoadGraph {
    let mut builder = RoadGraphBuilder::new("compact-junction");
    let residential = RoadType::Residential;
    let both = DirectionalAccess::Both;
    builder.push_way(way(1, (0.0, 0.0), (0.0, 0.002), 10, 11, residential, both));
    builder.push_way(way(
        2,
        (0.0, 0.002),
        (0.0, 0.004),
        11,
        12,
        residential,
        both,
    ));
    builder.push_way(way(
        3,
        (0.0, 0.002),
        (0.002, 0.002),
        11,
        13,
        residential,
        both,
    ));
    builder.push_way(way(
        4,
        (0.0, 0.004),
        (0.002, 0.004),
        12,
        14,
        residential,
        both,
    ));
    builder.push_way(way(
        5,
        (0.002, 0.004),
        (0.002, 0.002),
        14,
        13,
        residential,
        both,
    ));
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

/// Directed edge of OSM way `osm_way_id` from OSM node `from` to `to`.
fn edge_between(graph: &RoadGraph, osm_way_id: i64, from: i64, to: i64) -> u64 {
    graph
        .graph
        .edge_references()
        .find(|edge| {
            let info = graph
                .shared_edge_infos
                .iter()
                .find(|info| info.shared_edge_info_id == edge.weight().shared_edge_info_id)
                .expect("shared info");
            info.osm_way_id == osm_way_id
                && graph.graph.node(edge.source()).source_node_id == Some(from)
                && graph.graph.node(edge.target()).source_node_id == Some(to)
        })
        .map(|edge| edge.weight().edge_id)
        .expect("directed edge")
}

/// A road graph and the routing package written from it (to a file, then
/// opened again).
struct Fixture {
    graph: Arc<RoadGraph>,
    package: Arc<RoutingPackage>,
}

impl Fixture {
    /// The road graph's own view (the reference oracle's).
    fn access(&self) -> GraphAccess<'static> {
        GraphAccess::from_owned(
            self.graph.clone(),
            Arc::new(RouteGraphIndex::build(&self.graph)),
        )
    }

    fn reference(&self) -> ReferenceEngine<'static> {
        ReferenceEngine::from_access(self.access(), self.package.clone())
    }
}

fn persist(graph: &RoadGraph, path: &Path) -> Fixture {
    persist_with(graph, path, &crate::test_support::test_options())
}

/// [`persist`] with the package options `options`.
fn persist_with(graph: &RoadGraph, path: &Path, options: &PackageBuildOptions) -> Fixture {
    let bytes = serialize_road_graph(graph).unwrap();
    let container = inspect_road_graph_container(&bytes).unwrap();
    let manifest = build_road_graph_manifest_with_quality(
        graph,
        &container,
        RoadGraphQualityManifest::default(),
    );
    wayfarer_compiler::package_build::write_package(graph, Some(&manifest), path, options).unwrap();
    Fixture {
        graph: Arc::new(graph.clone()),
        package: Arc::new(RoutingPackage::open(path).unwrap()),
    }
}

/// The reference oracle over the road graph and an engine over its package.
fn engines(fixture: &Fixture) -> (ReferenceEngine<'static>, RoutingEngine) {
    (
        fixture.reference(),
        RoutingEngine::from_package(fixture.package.clone()),
    )
}

/// Requests both engines answer.
trait Router {
    fn route_request(&self, request: LegRequest) -> Result<LegResult, crate::RouteError>;
    fn matrix(&self, request: crate::RouteMatrixRequest) -> crate::RouteMatrixResult;
    fn isochrone(
        &self,
        request: crate::RouteIsochroneRequest,
    ) -> Result<crate::RouteIsochroneResult, crate::RouteError>;
}

impl Router for RoutingEngine {
    fn route_request(&self, request: LegRequest) -> Result<LegResult, crate::RouteError> {
        RoutingEngine::route_leg(self, request).map_err(|failure| failure.error)
    }
    fn matrix(&self, request: crate::RouteMatrixRequest) -> crate::RouteMatrixResult {
        RoutingEngine::matrix(self, request)
    }
    fn isochrone(
        &self,
        request: crate::RouteIsochroneRequest,
    ) -> Result<crate::RouteIsochroneResult, crate::RouteError> {
        RoutingEngine::isochrone(self, request)
    }
}

impl Router for ReferenceEngine<'_> {
    fn route_request(&self, request: LegRequest) -> Result<LegResult, crate::RouteError> {
        ReferenceEngine::route_leg(self, request)
    }
    fn matrix(&self, request: crate::RouteMatrixRequest) -> crate::RouteMatrixResult {
        ReferenceEngine::matrix(self, request)
    }
    fn isochrone(
        &self,
        request: crate::RouteIsochroneRequest,
    ) -> Result<crate::RouteIsochroneResult, crate::RouteError> {
        ReferenceEngine::isochrone(self, request)
    }
}

fn route(
    engine: &(impl Router + ?Sized),
    origin: GeoPoint,
    destination: GeoPoint,
    profile: MobilityProfile,
    configure: impl FnOnce(&mut LegRequest),
) -> Option<LegResult> {
    let mut request = LegRequest::new(origin, destination, profile);
    request.options.max_correlation_distance_m = 60;
    configure(&mut request);
    engine.route_request(request).ok()
}

#[allow(deprecated)]
#[test]
fn package_round_trips_and_rejects_outdated_or_corrupt_bytes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("grid.mrt");
    let road_graph = grid_graph();
    let metadata = wayfarer_compiler::package_build::package_metadata(&road_graph, None);
    let (writer, report) = wayfarer_compiler::package_build::build_package(
        &road_graph,
        &metadata,
        &crate::test_support::test_options(),
    )
    .unwrap();
    let bytes = writer.finish();
    let graph = RoutingPackage::from_bytes(&bytes).unwrap();
    assert_eq!(graph.counts().edge_count, road_graph.edge_count());
    assert_eq!(report.edge_count, road_graph.edge_count());
    assert_eq!(graph.graph_id(), road_graph.graph_id);
    assert!(graph.supports_profile(MobilityProfile::Wheeled));
    assert!(graph.supports_profile(MobilityProfile::Default));
    assert!(graph.supports_profile(MobilityProfile::OnFoot));
    assert!(!graph.supports_profile(MobilityProfile::Tracked));

    // Written, opened and verified, with one dataset hash.
    PackageFile::write_file(&path, &bytes).unwrap();
    let opened = RoutingPackage::open(&path).unwrap();
    assert_eq!(opened.dataset_hash(), graph.dataset_hash());
    let verified = RoutingPackage::verify(&path).unwrap();
    assert_eq!(verified.dataset_hash, graph.dataset_hash());
    assert_eq!(verified.byte_len as usize, bytes.len());
    // A source opens the same package: the file, or its bytes filled in
    // place (as a host copies them straight from its own buffer). Bytes
    // take every check whatever the validation says.
    let mut filled = PackageBytes::zeroed(bytes.len());
    filled.as_mut_slice().copy_from_slice(&bytes);
    assert_eq!(filled.as_slice(), &bytes[..]);
    for (source, validation) in [
        (PackageSource::from(path.as_path()), PackageValidation::Full),
        (PackageSource::from(filled), PackageValidation::Full),
        (
            PackageSource::Bytes(PackageBytes::copy_from_slice(&bytes)),
            PackageValidation::Trusted("wft1:not-a-token".into()),
        ),
    ] {
        let opened =
            RoutingPackage::open_source(source, RoutePackageMemoryProfile::Mobile, &validation)
                .unwrap();
        assert_eq!(opened.dataset_hash(), graph.dataset_hash());
        assert_eq!(opened.byte_len(), bytes.len());
        assert_eq!(opened.validation(), ValidationMode::Full);
        assert_eq!(opened.memory_profile(), RoutePackageMemoryProfile::Mobile);
    }
    let mut corrupt = PackageBytes::copy_from_slice(&bytes);
    corrupt.as_mut_slice()[0] ^= 0xff;
    assert!(matches!(
        RoutingPackage::open_source(
            corrupt.into(),
            RoutePackageMemoryProfile::Desktop,
            &PackageValidation::Full
        ),
        Err(RoutingPackageError::Invalid(_))
    ));
    // The same graph builds the same bytes.
    let (again, _) = wayfarer_compiler::package_build::build_package(
        &road_graph,
        &metadata,
        &crate::test_support::test_options(),
    )
    .unwrap();
    assert_eq!(again.finish(), bytes);

    let mut corrupt = bytes.to_vec();
    corrupt[0] ^= 0xff;
    assert!(matches!(
        RoutingPackage::from_bytes(&corrupt),
        Err(RoutingPackageError::Invalid(_))
    ));
    // A changed header field fails the root checksum.
    let mut corrupt = bytes.to_vec();
    corrupt[HEADER_COUNTS] ^= 1;
    assert!(matches!(
        RoutingPackage::from_bytes(&corrupt),
        Err(RoutingPackageError::Invalid(_))
    ));
    // An out-of-range edge target must be caught by validation, not by a
    // panic during search; verification also reports the section.
    let (offset, _) = graph.file().section_range(Section::EdgeBlocks);
    let mut corrupt = bytes.to_vec();
    corrupt[offset..offset + 4].copy_from_slice(&(u32::MAX / 2).to_le_bytes());
    assert!(matches!(
        RoutingPackage::from_bytes(&corrupt),
        Err(RoutingPackageError::Invalid(_))
    ));
    // A flipped bit that keeps the structure valid (a cost) opens, but
    // fails verification.
    let (offset, _) = graph.file().section_range(Section::EdgeCost);
    let mut corrupt = bytes.to_vec();
    corrupt[offset] ^= 1;
    assert!(RoutingPackage::from_bytes(&corrupt).is_ok());
    let corrupt_path = dir.path().join("corrupt.mrt");
    PackageFile::write_file(&corrupt_path, &corrupt).unwrap();
    let error = RoutingPackage::verify(&corrupt_path).unwrap_err();
    assert!(error.to_string().contains("EdgeCost"), "{error}");
    // Truncated files fail both.
    PackageFile::write_file(&corrupt_path, &bytes[..bytes.len() - 64]).unwrap();
    assert!(RoutingPackage::open(&corrupt_path).is_err());
    assert!(RoutingPackage::verify(&corrupt_path).is_err());

    // An older format is outdated (recompile), a newer one too new.
    let mut old = bytes.to_vec();
    old[HEADER_VERSION..HEADER_VERSION + 4].copy_from_slice(&0u32.to_le_bytes());
    PackageFile::write_file(&corrupt_path, &old).unwrap();
    for error in [
        RoutingPackage::open(&corrupt_path).unwrap_err(),
        RoutingPackage::verify(&corrupt_path).unwrap_err(),
    ] {
        assert!(matches!(error, RoutingPackageError::Outdated(_)), "{error}");
        assert!(error.to_string().contains("recompile"), "{error}");
    }
    let mut newer = bytes.to_vec();
    newer[HEADER_VERSION..HEADER_VERSION + 4]
        .copy_from_slice(&(wayfarer_package::format::MAX_READ_FORMAT_VERSION + 1).to_le_bytes());
    assert!(matches!(
        RoutingPackage::from_bytes(&newer),
        Err(RoutingPackageError::TooNew(_))
    ));
}

#[test]
fn package_search_matches_reference_costs_on_grid() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let points = [
        GeoPoint::new(0.00005, 0.0008),
        GeoPoint::new(0.0044, 0.0050),
        GeoPoint::new(0.0023, 0.0035),
        GeoPoint::new(0.0016, 0.0042),
        GeoPoint::new(0.0031, 0.0005),
        GeoPoint::new(0.0039, 0.0029),
    ];
    let mut compared = 0;
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in points {
            for destination in points {
                if origin == destination {
                    continue;
                }
                let expected = route(&oracle, origin, destination, profile, |_| {});
                let actual = route(&compact, origin, destination, profile, |_| {});
                assert_eq!(
                    expected.is_some(),
                    actual.is_some(),
                    "{profile:?} {origin:?} -> {destination:?}"
                );
                let (Some(expected), Some(actual)) = (expected, actual) else {
                    continue;
                };
                compared += 1;
                assert!(
                    (expected.cost - actual.cost).abs() <= 1e-3 * expected.cost.max(1.0),
                    "{profile:?} {origin:?} -> {destination:?}: reference {} vs compact {}",
                    expected.cost,
                    actual.cost
                );
                assert!(
                    (expected.duration_s - actual.duration_s).abs()
                        <= 1e-3 * expected.duration_s.max(1.0)
                );
            }
        }
    }
    assert!(
        compared > 20,
        "package search served only {compared} routes"
    );
}

/// The grid with signals on the primary row and at a secondary crossing, a
/// stop sign and a give-way sign.
fn signalled_grid_graph() -> RoadGraph {
    let at = |row: usize, col: usize, control| TrafficControlPoint {
        lat: GRID_LAT[row],
        lng: GRID_LNG[col],
        control,
        direction: TrafficControlDirection::Both,
    };
    grid_graph_with_controls(vec![
        at(2, 1, TrafficControl::TrafficSignals),
        at(2, 2, TrafficControl::TrafficSignals),
        at(2, 3, TrafficControl::CrossingSignals),
        at(1, 1, TrafficControl::Stop),
        at(3, 3, TrafficControl::GiveWay),
    ])
}

/// Junction delays enter durations the same way everywhere: routes equal the
/// reference's, legs add up to their routes, matrix cells to the routes
/// between their points, isochrones to the reference's; walks have none and
/// costs do not include them.
#[test]
fn junction_delays_agree_across_routes_legs_matrices_and_isochrones() {
    let dir = tempdir().unwrap();
    let signalled = persist(&signalled_grid_graph(), &dir.path().join("signals.mrt"));
    let plain = persist(&grid_graph(), &dir.path().join("plain.mrt"));
    let (oracle, compact) = engines(&signalled);
    let (_, unsignalled) = engines(&plain);
    let points = grid_points();
    let (mut delayed, mut controlled) = (0, 0);
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for origin in &points {
            for destination in &points {
                if origin == destination {
                    continue;
                }
                let (Some(expected), Some(actual)) = (
                    route(&oracle, *origin, *destination, profile, |_| {}),
                    route(&compact, *origin, *destination, profile, |_| {}),
                ) else {
                    continue;
                };
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                assert!(
                    (expected.duration_s - actual.duration_s).abs()
                        <= 1e-4 * expected.duration_s.max(1.0),
                    "{context}: reference {} vs package {}",
                    expected.duration_s,
                    actual.duration_s
                );
                let edges = &actual.legs[0].edges;
                let on_road: f64 = edges.iter().map(|edge| edge.duration_s).sum();
                let at_junctions: f64 = edges.iter().map(|edge| edge.junction_delay_s).sum();
                assert!(
                    (on_road + at_junctions - actual.duration_s).abs()
                        <= 1e-3 * actual.duration_s.max(1.0),
                    "{context}: legs {on_road} + {at_junctions} vs route {}",
                    actual.duration_s
                );
                let maneuvers: f64 = actual.maneuvers.iter().map(|m| m.duration_s).sum();
                assert!(
                    (maneuvers - on_road - at_junctions).abs() <= 1e-6 * maneuvers.max(1.0),
                    "{context}"
                );
                if profile == MobilityProfile::OnFoot {
                    assert_eq!(at_junctions, 0.0, "{context}");
                } else if at_junctions > 0.0 {
                    delayed += 1;
                }
                // Controls change durations only: costs and paths stay.
                let before = route(&unsignalled, *origin, *destination, profile, |_| {}).unwrap();
                assert_eq!(before.edge_ids, actual.edge_ids, "{context}");
                assert!(
                    (before.cost - actual.cost).abs() <= 1e-9 * actual.cost,
                    "{context}"
                );
                assert!(actual.duration_s >= before.duration_s - 1e-6, "{context}");
                if actual.duration_s > before.duration_s + 2.0 {
                    controlled += 1;
                }
            }
        }
        // Pairwise cells are the routes between their points, rows (more
        // targets than the pairwise cut-off) the reference's cells.
        let cells = matrix(&compact, points.clone(), points.clone(), profile);
        for cell in &cells.cells {
            let (Some(duration), Some(route)) = (
                cell.duration_s,
                route(
                    &compact,
                    points[cell.source_index],
                    points[cell.target_index],
                    profile,
                    |_| {},
                ),
            ) else {
                continue;
            };
            assert!(
                (route.duration_s - duration).abs() <= 1e-6 * duration.max(1.0),
                "{profile:?} cell {}->{}: matrix {duration} vs route {}",
                cell.source_index,
                cell.target_index,
                route.duration_s
            );
        }
        let targets = (0..60)
            .map(|index| {
                let (row, col) = (index / 8, index % 8);
                GeoPoint::new(
                    0.0002 + 0.0040 * row as f64 / 7.0,
                    0.0003 + 0.0047 * col as f64 / 7.0,
                )
            })
            .collect::<Vec<_>>();
        let expected = matrix(&oracle, points[..3].to_vec(), targets.clone(), profile);
        let actual = matrix(&compact, points[..3].to_vec(), targets, profile);
        assert_matrix_parity(&expected, &actual);
        for (left, right) in expected.cells.iter().zip(&actual.cells) {
            if let (Some(left), Some(right)) = (left.duration_s, right.duration_s) {
                assert!((left - right).abs() <= 1e-4 * left.max(1.0), "{profile:?}");
            }
        }
        let limits = match profile {
            MobilityProfile::OnFoot => [60.0, 150.0, 300.0],
            _ => [20.0, 45.0, 90.0],
        };
        let request = grid_isochrone_request(profile, limits);
        let expected = oracle.isochrone(request.clone()).unwrap();
        let actual = compact.isochrone(request).unwrap();
        assert_isochrone_parity(&expected, &actual, &format!("{profile:?} signalled"));
    }
    assert!(delayed > 10, "only {delayed} drives met a junction delay");
    assert!(controlled > 5, "only {controlled} drives met a control");
}

#[test]
fn package_search_honours_turn_restriction_keyed_by_osm_via_node() {
    let dir = tempdir().unwrap();
    let mut graph = junction_graph();
    let from = edge_between(&graph, 1, 10, 11);
    let to = edge_between(&graph, 3, 11, 13);
    // Real archives carry the OSM via-node id (here 11), not a graph index.
    graph.set_resolved_restrictions(vec![ResolvedEdgeRestriction::Simple {
        relation_id: 77,
        restriction: "no_left_turn".into(),
        from_edge_id: from,
        to_edge_id: to,
        via_node_id: 11,
        osm_mode_mask: OsmMode::MOTOR_VEHICLE,
        mobility_mode_mask: MobilityMode::WHEELED,
    }]);
    let reader = persist(&graph, &dir.path().join("junction.mrt"));
    let (oracle, compact) = engines(&reader);
    let origin = GeoPoint::new(0.0, 0.0004);
    let destination = GeoPoint::new(0.0016, 0.002);

    let restricted = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        |_| {},
    )
    .expect("detour exists");
    assert!(
        !restricted
            .edge_ids
            .windows(2)
            .any(|pair| pair == [from, to]),
        "package route used the banned turn: {:?}",
        restricted.edge_ids
    );
    let reference = route(
        &oracle,
        origin,
        destination,
        MobilityProfile::Wheeled,
        |_| {},
    )
    .expect("detour exists");
    assert_eq!(reference.edge_ids, restricted.edge_ids);

    // The restriction is wheeled-only: walkers take the direct branch.
    let walk = route(
        &compact,
        origin,
        destination,
        MobilityProfile::OnFoot,
        |_| {},
    )
    .expect("walk route");
    assert!(walk.edge_ids.windows(2).any(|pair| pair == [from, to]));
}

/// A restriction row that binds no routed mode (mobility mask 0, as a road
/// graph resolved before `restriction:hgv` and the like were left out still
/// carries) bans the turn for no profile, in the package and the oracle.
#[test]
fn restriction_binding_no_routed_mode_bans_no_turn() {
    let dir = tempdir().unwrap();
    let mut graph = junction_graph();
    let from = edge_between(&graph, 1, 10, 11);
    let to = edge_between(&graph, 3, 11, 13);
    graph.set_resolved_restrictions(vec![ResolvedEdgeRestriction::Simple {
        relation_id: 78,
        restriction: "no_left_turn".into(),
        from_edge_id: from,
        to_edge_id: to,
        via_node_id: 11,
        osm_mode_mask: OsmMode::HGV,
        mobility_mode_mask: 0,
    }]);
    let reader = persist(&graph, &dir.path().join("junction.mrt"));
    let (oracle, compact) = engines(&reader);
    let origin = GeoPoint::new(0.0, 0.0004);
    let destination = GeoPoint::new(0.0016, 0.002);
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let routes = [
            route(&oracle, origin, destination, profile, |_| {}),
            route(&compact, origin, destination, profile, |_| {}),
        ];
        for routed in routes {
            let routed = routed.expect("route");
            assert!(
                routed.edge_ids.windows(2).any(|pair| pair == [from, to]),
                "{profile:?} avoided a turn no profile is banned from: {:?}",
                routed.edge_ids
            );
        }
    }
}

/// Plain routes, matrices and isochrones carry compact edges from correlation
/// to the result, so they never build the edge id lookup; a request
/// that names an edge id does.
#[test]
fn plain_requests_leave_the_edge_id_lookup_unbuilt() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let package = reader.package.clone();
    let engine = RoutingEngine::from_package(package.clone());
    let many_targets = many_grid_targets();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for (origin, destination) in grid_points().iter().zip(grid_points().iter().rev()) {
            let routed = route(&engine, *origin, *destination, profile, |_| {});
            assert!(routed.is_some_and(|route| !route.edge_ids.is_empty()));
        }
        // Pairwise cells and rows, few and many sources.
        let cells = matrix(&engine, grid_points(), grid_points(), profile);
        assert!(cells.cells.iter().any(|cell| cell.cost.is_some()));
        let rows = matrix(
            &engine,
            grid_points()[..2].to_vec(),
            many_targets.clone(),
            profile,
        );
        assert!(rows.cells.iter().any(|cell| cell.cost.is_some()));
        let square = matrix(&engine, many_targets.clone(), many_targets.clone(), profile);
        assert!(square.cells.iter().any(|cell| cell.cost.is_some()));
        let limits = isochrone_limits(profile);
        let isochrone = engine
            .isochrone(grid_isochrone_request(profile, limits))
            .unwrap();
        assert!(!isochrone.buckets.is_empty());
        assert!(
            !package.file().edge_id_lookup_built(),
            "{profile:?}: a plain request built the edge id lookup"
        );
    }
    // A request naming an edge id builds it.
    let edge_id = route(
        &engine,
        grid_points()[0],
        grid_points()[1],
        MobilityProfile::Wheeled,
        |_| {},
    )
    .unwrap()
    .edge_ids[0];
    route(
        &engine,
        grid_points()[0],
        grid_points()[1],
        MobilityProfile::Wheeled,
        |request| {
            request.options.blocked_edge_ids.insert(edge_id);
        },
    );
    assert!(package.file().edge_id_lookup_built());
}

#[test]
fn package_search_honours_blocked_edges_like_reference() {
    let dir = tempdir().unwrap();
    let graph = junction_graph();
    let reader = persist(&graph, &dir.path().join("junction.mrt"));
    let (oracle, compact) = engines(&reader);
    let blocked = edge_between(&graph, 3, 11, 13);
    let origin = GeoPoint::new(0.0, 0.0004);
    let destination = GeoPoint::new(0.0016, 0.002);
    let block = |request: &mut LegRequest| {
        request.options.blocked_edge_ids.insert(blocked);
    };

    let direct = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        |_| {},
    )
    .unwrap();
    assert!(direct.edge_ids.contains(&blocked));
    let detour = route(
        &compact,
        origin,
        destination,
        MobilityProfile::Wheeled,
        block,
    )
    .unwrap();
    assert!(!detour.edge_ids.contains(&blocked));
    let reference = route(
        &oracle,
        origin,
        destination,
        MobilityProfile::Wheeled,
        block,
    )
    .unwrap();
    assert_eq!(reference.edge_ids, detour.edge_ids);
    assert!((reference.cost - detour.cost).abs() <= 1e-3 * reference.cost);
}

fn grid_points() -> Vec<GeoPoint> {
    vec![
        GeoPoint::new(0.00005, 0.0008),
        GeoPoint::new(0.0044, 0.0050),
        GeoPoint::new(0.0023, 0.0035),
        GeoPoint::new(0.0016, 0.0042),
        GeoPoint::new(0.0031, 0.0005),
        GeoPoint::new(0.0039, 0.0029),
    ]
}

fn matrix(
    engine: &(impl Router + ?Sized),
    sources: Vec<GeoPoint>,
    targets: Vec<GeoPoint>,
    profile: MobilityProfile,
) -> crate::RouteMatrixResult {
    let mut request = crate::RouteMatrixRequest::new(sources, targets, profile);
    request.options.max_correlation_distance_m = 60;
    engine.matrix(request)
}

/// Compact cells are exact shortest paths, as the reference cells are: equal
/// statuses and costs (up to the compact columns' f32 rounding).
fn assert_matrix_parity(reference: &crate::RouteMatrixResult, compact: &crate::RouteMatrixResult) {
    assert_eq!(reference.cells.len(), compact.cells.len());
    for (expected, actual) in reference.cells.iter().zip(&compact.cells) {
        let cell = (expected.source_index, expected.target_index);
        assert_eq!(expected.status, actual.status, "cell {cell:?}");
        let (Some(expected_cost), Some(actual_cost)) = (expected.cost, actual.cost) else {
            continue;
        };
        assert!(
            (actual_cost - expected_cost).abs() <= 1e-4 * expected_cost.max(1.0),
            "cell {cell:?}: reference {expected_cost} vs compact {actual_cost}"
        );
    }
}

#[test]
fn package_matrix_matches_reference_matrix_on_grid() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let expected = matrix(&oracle, grid_points(), grid_points(), profile);
        let actual = matrix(&compact, grid_points(), grid_points(), profile);
        assert_matrix_parity(&expected, &actual);
        // A pairwise cell is the route between the same two points.
        for cell in &actual.cells {
            if cell.source_index == cell.target_index {
                continue;
            }
            let (Some(cost), Some(route)) = (
                cell.cost,
                route(
                    &compact,
                    grid_points()[cell.source_index],
                    grid_points()[cell.target_index],
                    profile,
                    |_| {},
                ),
            ) else {
                continue;
            };
            assert!(
                (route.cost - cost).abs() <= 1e-6 * cost.max(1.0),
                "{profile:?} cell {}->{}: matrix {cost} vs route {}",
                cell.source_index,
                cell.target_index,
                route.cost
            );
        }
    }
}

#[test]
fn package_one_to_many_matrix_matches_reference_matrix_on_grid() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    // More targets than the pairwise cut-off, so rows share one expansion.
    let targets = (0..60)
        .map(|index| {
            let (row, col) = (index / 8, index % 8);
            GeoPoint::new(
                0.0002 + 0.0040 * row as f64 / 7.0,
                0.0003 + 0.0047 * col as f64 / 7.0,
            )
        })
        .collect::<Vec<_>>();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let expected = matrix(
            &oracle,
            grid_points()[..3].to_vec(),
            targets.clone(),
            profile,
        );
        let actual = matrix(
            &compact,
            grid_points()[..3].to_vec(),
            targets.clone(),
            profile,
        );
        assert_matrix_parity(&expected, &actual);
        assert!(
            actual
                .cells
                .iter()
                .filter(|cell| cell.cost.is_some())
                .count()
                > 100
        );
    }
}

#[test]
fn package_isochrone_matches_reference_isochrone_on_grid() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    for (profile, limits) in [
        (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
        (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
    ] {
        let mut request = crate::RouteIsochroneRequest::new(
            GeoPoint::new(0.0023, 0.0035),
            profile,
            limits
                .iter()
                .map(|limit| crate::RouteIsochroneContour {
                    contour: *limit,
                    metric: crate::RouteIsochroneMetric::TimeSeconds,
                })
                .chain(std::iter::once(crate::RouteIsochroneContour {
                    contour: limits[1],
                    metric: crate::RouteIsochroneMetric::Cost,
                }))
                .collect(),
        );
        request.options.max_correlation_distance_m = 60;
        let expected = oracle.isochrone(request.clone()).unwrap();
        let actual = compact.isochrone(request).unwrap();
        assert_isochrone_parity(&expected, &actual, &format!("{profile:?}"));
    }
}

/// Directed grid edge from grid node `from` to `to`, as (row, col).
fn grid_edge(graph: &RoadGraph, from: (usize, usize), to: (usize, usize)) -> u64 {
    let node = |(row, col): (usize, usize)| Some(1_000 + (row * 10 + col) as i64);
    graph
        .graph
        .edge_references()
        .find(|edge| {
            graph.graph.node(edge.source()).source_node_id == node(from)
                && graph.graph.node(edge.target()).source_node_id == node(to)
        })
        .map(|edge| edge.weight().edge_id)
        .expect("grid edge")
}

/// Blocks, avoids and multiplies grid edges, whole and by range, including
/// multipliers below 1 (which become discount gates). Returns the blocked
/// edges.
fn apply_per_edge_options(graph: &RoadGraph, options: &mut crate::RouteOptions) -> Vec<u64> {
    let blocked = vec![
        grid_edge(graph, (2, 1), (2, 2)),
        grid_edge(graph, (2, 2), (2, 1)),
        grid_edge(graph, (4, 2), (4, 3)),
    ];
    options.blocked_edge_ids.extend(&blocked[..2]);
    options.blocked_edge_ranges.push(crate::RouteEdgeRange {
        edge_id: blocked[2],
        start_fraction: 0.4,
        end_fraction: 0.6,
    });
    options
        .avoided_edge_ids
        .insert(grid_edge(graph, (2, 3), (2, 2)));
    options
        .avoided_edge_ranges
        .push(crate::RouteEdgeAvoidanceRange {
            edge_id: grid_edge(graph, (1, 0), (1, 1)),
            start_fraction: 0.0,
            end_fraction: 0.5,
        });
    for (from, to, multiplier) in [
        ((1, 2), (2, 2), 3.0),
        ((2, 2), (1, 2), 3.0),
        ((2, 3), (2, 4), 0.3),
        ((3, 2), (3, 3), 0.5),
        ((3, 3), (3, 2), 0.5),
    ] {
        options
            .edge_cost_multipliers
            .insert(grid_edge(graph, from, to), multiplier);
    }
    options
        .edge_cost_multiplier_ranges
        .push(crate::RouteEdgeCostMultiplierRange {
            edge_id: grid_edge(graph, (0, 1), (0, 2)),
            start_fraction: 0.2,
            end_fraction: 0.7,
            multiplier: 4.0,
        });
    blocked
}

/// More targets than any profile's pairwise cut-off, so rows share one
/// expansion.
fn many_grid_targets() -> Vec<GeoPoint> {
    (0..120)
        .map(|index| {
            let (row, col) = (index / 10, index % 10);
            GeoPoint::new(
                0.0002 + 0.0040 * row as f64 / 11.0,
                0.0003 + 0.0047 * col as f64 / 9.0,
            )
        })
        .collect()
}

#[test]
fn package_matrix_honours_per_edge_options_like_reference() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let request = |sources: &[GeoPoint], targets: &[GeoPoint], profile| {
        let mut request =
            crate::RouteMatrixRequest::new(sources.to_vec(), targets.to_vec(), profile);
        request.options.max_correlation_distance_m = 60;
        let blocked = apply_per_edge_options(&graph, &mut request.options);
        (request, blocked)
    };
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        // Pairwise (few targets) and one-to-many rows (more than the cut-off).
        for (sources, targets) in [
            (grid_points(), grid_points()),
            (grid_points()[..3].to_vec(), many_grid_targets()),
        ] {
            let (request, blocked) = request(&sources, &targets, profile);
            let expected = oracle.matrix(request.clone());
            let actual = compact.matrix(request.clone());
            assert_matrix_parity(&expected, &actual);
            for cell in &actual.cells {
                assert!(
                    !cell.edge_ids.iter().any(|edge| blocked.contains(edge)),
                    "{profile:?} cell {}->{} crosses a blocked edge",
                    cell.source_index,
                    cell.target_index
                );
            }
            let plain = matrix(&compact, sources.clone(), targets.clone(), profile);
            assert!(
                plain
                    .cells
                    .iter()
                    .zip(&actual.cells)
                    .any(|(plain, actual)| plain.cost != actual.cost),
                "{profile:?}: the options changed no cell"
            );
            if targets.len() > sources.len() {
                continue;
            }
            // Pairwise cells are exact: the reference route with the same
            // options.
            for cell in &actual.cells {
                if cell.source_index == cell.target_index {
                    continue;
                }
                let reference = route(
                    &oracle,
                    sources[cell.source_index],
                    targets[cell.target_index],
                    profile,
                    |route| route.options = request.options.clone(),
                );
                assert_eq!(cell.cost.is_some(), reference.is_some());
                let (Some(cost), Some(reference)) = (cell.cost, reference) else {
                    continue;
                };
                assert!(
                    (reference.cost - cost).abs() <= 1e-3 * cost.max(1.0),
                    "{profile:?} cell {}->{}: matrix {cost} vs reference route {}",
                    cell.source_index,
                    cell.target_index,
                    reference.cost
                );
            }
        }
    }
}

fn assert_isochrone_parity(
    expected: &crate::RouteIsochroneResult,
    actual: &crate::RouteIsochroneResult,
    context: &str,
) {
    assert_bucket_parity(&expected.buckets, &actual.buckets, context);
}

/// [`assert_isochrone_parity`] on buckets alone.
fn assert_bucket_parity(
    expected: &[crate::RouteIsochroneBucket],
    actual: &[crate::RouteIsochroneBucket],
    context: &str,
) {
    assert_eq!(expected.len(), actual.len());
    for (expected, actual) in expected.iter().zip(actual) {
        let bucket = format!("{context} {:?} {}", expected.metric, expected.contour);
        assert_eq!(expected.edge_ids, actual.edge_ids, "{bucket}");
        // Two equal-cost predecessors can make either engine report the same
        // crossing twice (equal up to f32 summation order, which moves its
        // fraction by about 1e-7 of an edge); compare distinct crossings.
        let distinct = |fragments: &[crate::RouteIsochroneBoundaryFragment]| {
            let mut kept: Vec<crate::RouteIsochroneBoundaryFragment> = Vec::new();
            for fragment in fragments {
                if !kept.iter().any(|seen| {
                    seen.edge_id == fragment.edge_id
                        && (seen.end_fraction - fragment.end_fraction).abs() < 1e-6
                        && (seen.start_metric - fragment.start_metric).abs()
                            < 1e-6 * fragment.start_metric.abs().max(1.0)
                }) {
                    kept.push(fragment.clone());
                }
            }
            kept
        };
        let (expected_fragments, actual_fragments) = (
            distinct(&expected.boundary_fragments),
            distinct(&actual.boundary_fragments),
        );
        assert_eq!(expected_fragments.len(), actual_fragments.len(), "{bucket}");
        for (left, right) in expected_fragments.iter().zip(&actual_fragments) {
            assert_eq!(left.edge_id, right.edge_id, "{bucket}");
            assert!(
                (left.end_fraction - right.end_fraction).abs() < 1e-4,
                "{bucket}"
            );
            assert!(left.end.distance_to(right.end) < 0.05, "{bucket}");
        }
    }
}

fn grid_isochrone_request(
    profile: MobilityProfile,
    limits: [f64; 3],
) -> crate::RouteIsochroneRequest {
    let mut request = crate::RouteIsochroneRequest::new(
        GeoPoint::new(0.0023, 0.0035),
        profile,
        limits
            .iter()
            .map(|limit| crate::RouteIsochroneContour {
                contour: *limit,
                metric: crate::RouteIsochroneMetric::TimeSeconds,
            })
            .chain([
                crate::RouteIsochroneContour {
                    contour: limits[1],
                    metric: crate::RouteIsochroneMetric::Cost,
                },
                crate::RouteIsochroneContour {
                    contour: 250.0,
                    metric: crate::RouteIsochroneMetric::DistanceM,
                },
            ])
            .collect(),
    );
    request.options.max_correlation_distance_m = 60;
    request
}

/// Distance contours bound the length of the cheapest path to each point,
/// on the package, the patch and the reference alike; a longer limit reaches
/// more.
#[test]
fn package_isochrone_distance_contours_match_reference_on_grid() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    // A full block, and a connector no path can afford so that the patch
    // searches: the reference blocks the same edge.
    let blocked_edge = grid_edge(&graph, (2, 2), (2, 3));
    let mut overlay = crate::RouteDynamicOverlay::from_blocked_ranges(&[crate::RouteEdgeRange {
        edge_id: blocked_edge,
        start_fraction: 0.0,
        end_fraction: 1.0,
    }]);
    overlay.virtual_edges.push(edge_connector(
        0,
        crate::RouteDynamicVirtualEdgeKind::CrossCountry,
        (grid_edge(&graph, (2, 3), (2, 4)), 0.35),
        (grid_edge(&graph, (3, 2), (3, 3)), 0.6),
        1e7,
    ));
    overlay.refresh_diagnostics();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let mut request = crate::RouteIsochroneRequest::new(
            GeoPoint::new(0.0023, 0.0035),
            profile,
            [120.0, 250.0, 400.0]
                .iter()
                .map(|limit| crate::RouteIsochroneContour {
                    contour: *limit,
                    metric: crate::RouteIsochroneMetric::DistanceM,
                })
                .collect(),
        );
        request.options.max_correlation_distance_m = 60;
        let expected = oracle.isochrone(request.clone()).unwrap();
        let actual = compact.isochrone(request.clone()).unwrap();
        assert_isochrone_parity(&expected, &actual, &format!("{profile:?}"));
        for pair in actual.buckets.windows(2) {
            assert!(
                pair[0].edge_ids.len() < pair[1].edge_ids.len(),
                "{profile:?}: {} m reaches no more than {} m",
                pair[1].contour,
                pair[0].contour
            );
            assert!(
                pair[0]
                    .edge_ids
                    .iter()
                    .all(|edge| pair[1].edge_ids.contains(edge))
            );
        }
        // Each crossing ends exactly at its contour's distance.
        for bucket in &actual.buckets {
            assert!(!bucket.boundary_fragments.is_empty(), "{profile:?}");
            for fragment in &bucket.boundary_fragments {
                assert_eq!(fragment.end_metric, bucket.contour);
                assert!(fragment.start_metric < bucket.contour);
            }
        }
        let mut blocked = request.clone();
        blocked.options.blocked_edge_ids.insert(blocked_edge);
        let expected = oracle.isochrone(blocked).unwrap();
        request.options.dynamic_overlay = Some(overlay.clone());
        let actual = compact.isochrone(request).unwrap();
        assert_isochrone_parity(&expected, &actual, &format!("{profile:?} patch"));
    }
}

#[test]
fn package_isochrone_honours_per_edge_options_like_reference() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    for (profile, limits) in [
        (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
        (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
    ] {
        let plain = compact
            .isochrone(grid_isochrone_request(profile, limits))
            .unwrap();
        let mut request = grid_isochrone_request(profile, limits);
        let blocked = apply_per_edge_options(&graph, &mut request.options);
        let expected = oracle.isochrone(request.clone()).unwrap();
        let actual = compact.isochrone(request).unwrap();
        assert_isochrone_parity(&expected, &actual, &format!("{profile:?}"));
        assert!(
            actual
                .buckets
                .iter()
                .all(|bucket| !bucket.edge_ids.iter().any(|edge| blocked.contains(edge))),
            "{profile:?}: a blocked edge was reached"
        );
        assert_ne!(
            plain.buckets, actual.buckets,
            "{profile:?}: the options changed nothing"
        );
    }
}

#[test]
fn empty_dynamic_overlay_keeps_requests_on_the_package() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let empty = Some(crate::RouteDynamicOverlay::default());
    let points = grid_points();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let plain = route(&compact, points[0], points[1], profile, |_| {}).unwrap();
        let overlaid = route(&compact, points[0], points[1], profile, |request| {
            request.options.dynamic_overlay = empty.clone();
        })
        .unwrap();
        assert_eq!(plain.edge_ids, overlaid.edge_ids);
        assert_eq!(plain.cost, overlaid.cost);
        let mut request = crate::RouteMatrixRequest::new(points.clone(), points.clone(), profile);
        request.options.max_correlation_distance_m = 60;
        let plain = compact.matrix(request.clone());
        request.options.dynamic_overlay = empty.clone();
        assert_eq!(plain.cells, compact.matrix(request).cells);

        let request = grid_isochrone_request(profile, [20.0, 45.0, 90.0]);
        let plain = compact.isochrone(request.clone()).unwrap();
        let mut overlaid = request;
        overlaid.options.dynamic_overlay = empty.clone();
        assert_eq!(plain.buckets, compact.isochrone(overlaid).unwrap().buckets);
    }
}

#[test]
fn isochrone_stops_at_its_expansion_budget_and_reports_truncation() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let engines: [(&str, &dyn Router); 2] = [("reference", &oracle), ("compact", &compact)];
    for (name, engine) in engines {
        for (profile, limits) in [
            (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
            (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
        ] {
            let context = format!("{name} {profile:?}");
            let mut request = grid_isochrone_request(profile, limits);
            let full = engine.isochrone(request.clone()).unwrap();
            assert!(!full.truncated, "{context}");

            // A budget the search never reaches changes nothing.
            request.max_expansion_edge_count = Some(full.visited_edge_count);
            let exact = engine.isochrone(request.clone()).unwrap();
            assert!(!exact.truncated, "{context}");
            assert_eq!(exact.buckets, full.buckets, "{context}");

            let budget = full.visited_edge_count / 3;
            request.max_expansion_edge_count = Some(budget);
            let cut = engine.isochrone(request).unwrap();
            assert!(cut.truncated, "{context}");
            // The search stops at the first edge over budget.
            assert_eq!(cut.visited_edge_count, budget + 1, "{context}");
            assert!(
                cut.settled_node_count < full.settled_node_count,
                "{context}"
            );
            // What a truncated search reports is reachable, just incomplete.
            for (cut, full) in cut.buckets.iter().zip(&full.buckets) {
                assert!(
                    cut.edge_ids
                        .iter()
                        .all(|edge| full.edge_ids.binary_search(edge).is_ok()),
                    "{context}"
                );
            }
            assert!(
                cut.buckets
                    .iter()
                    .zip(&full.buckets)
                    .any(|(cut, full)| cut.edge_ids.len() < full.edge_ids.len()),
                "{context}"
            );
        }
    }
}

fn budget_matrix(
    engine: &dyn Router,
    sources: &[GeoPoint],
    targets: &[GeoPoint],
    profile: MobilityProfile,
    budget: Option<usize>,
) -> crate::RouteMatrixResult {
    let mut request = crate::RouteMatrixRequest::new(sources.to_vec(), targets.to_vec(), profile);
    request.options.max_correlation_distance_m = 60;
    request.options.max_visited_edge_count = budget;
    engine.matrix(request)
}

/// The grid with the three ways at node (2, 3) destination-only: a block
/// that [`grid_points`] start and end both inside and around.
fn grid_with_private_block() -> RoadGraph {
    grid_graph_with(Vec::new(), |way, from, to| {
        way.is_destination_only = matches!(
            (from, to),
            ((2, 2), (2, 3)) | ((2, 3), (2, 4)) | ((1, 3), (2, 3))
        );
    })
}

/// Routes, matrices and isochrones confined to destination-only pockets
/// (drives) and not (walkers) agree with the reference.
#[test]
fn destination_only_pockets_match_the_reference() {
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let graph = grid_with_private_block();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    // Matrices answered from the turn CCH: pockets searched locally.
    let turns = column_walks::turn_potential_engine(&reader, &dir.path().join("grid.mrt"));
    for profile in [
        MobilityProfile::Wheeled,
        MobilityProfile::Tracked,
        MobilityProfile::OnFoot,
    ] {
        for origin in grid_points() {
            for destination in grid_points() {
                let context = format!("{profile:?} {origin:?} -> {destination:?}");
                let expected = route(&oracle, origin, destination, profile, |_| {});
                let turned = route(&turns, origin, destination, profile, |_| {});
                if let (Some(expected), Some(turned)) = (&expected, &turned) {
                    assert!(
                        (expected.cost - turned.cost).abs() <= 1e-3 * expected.cost.max(1.0),
                        "{context} turns: {} vs {}",
                        expected.cost,
                        turned.cost
                    );
                } else {
                    assert_eq!(expected.is_some(), turned.is_some(), "{context} turns");
                }
                for walks_off in [false, true] {
                    crate::package::search::walks::set_off(walks_off);
                    let actual = route(&compact, origin, destination, profile, |_| {});
                    crate::package::search::walks::set_off(false);
                    let (Some(expected), Some(actual)) = (&expected, actual) else {
                        panic!("{context}: only one engine routed");
                    };
                    assert!(
                        (expected.cost - actual.cost).abs() <= 1e-3 * expected.cost.max(1.0),
                        "{context} walks off {walks_off}: {} vs {}",
                        expected.cost,
                        actual.cost
                    );
                    assert_eq!(
                        expected.diagnostics.destination_only_relaxed_retry_count,
                        actual.diagnostics.destination_only_relaxed_retry_count,
                        "{context}"
                    );
                }
            }
        }
        let expected = matrix(&oracle, grid_points(), grid_points(), profile);
        for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
            test_mode::set(Some(mode));
            let actual = matrix(&compact, grid_points(), grid_points(), profile);
            test_mode::set(None);
            assert_matrix_parity(&expected, &actual);
        }
        // Without edge ids, which the turn matrix does not report.
        let mut request = crate::RouteMatrixRequest::new(grid_points(), grid_points(), profile);
        request.options.max_correlation_distance_m = 60;
        request.include_edge_ids = false;
        test_mode::set_turns(Some(true));
        let actual = turns.matrix(request);
        test_mode::set_turns(None);
        assert_matrix_parity(&expected, &actual);
        for origin in [
            GeoPoint::new(0.0023, 0.0035),
            GeoPoint::new(0.00005, 0.0008),
        ] {
            let limits = match profile {
                MobilityProfile::OnFoot => [60.0, 150.0, 300.0],
                _ => [20.0, 45.0, 90.0],
            };
            let mut request = grid_isochrone_request(profile, limits);
            request.origin = origin;
            let expected = oracle.isochrone(request.clone()).unwrap();
            let actual = compact.isochrone(request).unwrap();
            assert_isochrone_parity(&expected, &actual, &format!("{profile:?} {origin:?}"));
        }
    }
}

/// Pockets found by walks are the components a union-find over every
/// destination-only edge gives, each named by its least edge.
#[test]
fn walked_pockets_are_the_destination_only_components() {
    use wayfarer_costing::EdgeCostFlags;
    let dir = tempdir().unwrap();
    let reader = persist(&grid_with_private_block(), &dir.path().join("grid.mrt"));
    let package = reader.package.clone();
    let view = package.view();
    let mut walked_any = false;
    for profile in ALL_TEST_PROFILES {
        let bit = view.profile_bit(profile);
        let holds = |edge: u32| {
            let tuple = view.cost_tuple(view.edge_shared_info[edge as usize] as usize);
            view.edge_access(edge as usize).profiles() & bit != 0
                && EdgeCostFlags(view.si_cost_flags[tuple]).has(EdgeCostFlags::DESTINATION_ONLY)
        };
        let mut parent = (0..view.node_count as u32).collect::<Vec<_>>();
        fn find(parent: &mut [u32], mut node: u32) -> u32 {
            while parent[node as usize] != node {
                node = parent[node as usize];
            }
            node
        }
        let held = (0..view.edge_count as u32)
            .filter(|edge| holds(*edge))
            .collect::<Vec<_>>();
        for edge in &held {
            let a = find(&mut parent, view.edge_source(*edge as usize));
            let b = find(&mut parent, view.edge_target(*edge as usize));
            parent[a.max(b) as usize] = a.min(b);
        }
        let mut components = std::collections::BTreeMap::<u32, Vec<u32>>::new();
        for edge in &held {
            let root = find(&mut parent, view.edge_source(*edge as usize));
            components.entry(root).or_default().push(*edge);
        }
        let pockets = package.destination_pockets(profile);
        assert!(!pockets.is_empty(), "{profile:?}");
        for edge in 0..view.edge_count as u32 {
            assert_eq!(
                pockets.pocket_of(&view, edge).is_some(),
                holds(edge),
                "{profile:?} {edge}"
            );
        }
        for members in components.values() {
            for edge in members {
                assert_eq!(
                    pockets.pocket_of(&view, *edge),
                    Some(members[0]),
                    "{profile:?}"
                );
            }
            assert_eq!(&*pockets.pocket_edges(members[0]), members.as_slice());
            walked_any = true;
        }
    }
    assert!(walked_any);
}

/// The grid with its 2x2 north-west corner ringed by destination-only ways:
/// a drive between the corner and the rest needs the relaxed pass.
fn grid_with_private_ring() -> RoadGraph {
    grid_graph_with(Vec::new(), |way, from, to| {
        way.is_destination_only = matches!(
            (from, to),
            ((0, 1), (0, 2)) | ((1, 1), (1, 2)) | ((1, 0), (2, 0)) | ((1, 1), (2, 1))
        );
    })
}

/// A matrix's relaxed pass searches only the cells the strict pass could not
/// connect (in rows, only their sources), and every cell is the one the old
/// relaxed re-run of the whole matrix gave.
#[test]
fn the_relaxed_matrix_pass_searches_only_retried_cells() {
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let reader = persist(&grid_with_private_ring(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    // Source 0 is inside the ring (on the corner's top edge), the other
    // points outside it.
    let sources = grid_points();
    let targets = grid_points()[1..].to_vec();
    let run = |mode, full| {
        test_mode::set(Some(mode));
        test_mode::set_full_relaxed_pass(full);
        let result = matrix(
            &compact,
            sources.clone(),
            targets.clone(),
            MobilityProfile::Wheeled,
        );
        test_mode::set_full_relaxed_pass(false);
        test_mode::set(None);
        result
    };
    for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
        let only = run(mode, false);
        let full = run(mode, true);
        assert_eq!(only.cells, full.cells, "{mode:?}");
        // The corner reaches every target across the ring.
        for cell in &only.cells {
            assert_eq!(
                cell.status,
                crate::RouteMatrixCellStatus::Reachable,
                "{mode:?} {cell:?}"
            );
        }
        let strict = sources.len();
        assert_eq!(full.source_expansion_count, 2 * strict, "{mode:?}");
        assert_eq!(only.source_expansion_count, strict + 1, "{mode:?}");
        assert!(
            only.visited_edge_count < full.visited_edge_count,
            "{mode:?}"
        );
    }
}

/// The 60 matrix targets of the one-to-many tests, a lattice over the grid.
fn grid_lattice() -> Vec<GeoPoint> {
    (0..60)
        .map(|index| {
            let (row, col) = (index / 8, index % 8);
            GeoPoint::new(
                0.0002 + 0.0040 * row as f64 / 7.0,
                0.0003 + 0.0047 * col as f64 / 7.0,
            )
        })
        .collect()
}

/// `engine.nearest` against the `k` cheapest reachable cells of the full
/// matrix row (or column) searched by rows, as the early-stopping row is:
/// the same targets in the same order, at the same costs. Returns the
/// nearest search's visited edges and the full row's.
fn assert_nearest_is_the_cheapest_cells(
    engine: &RoutingEngine,
    source: GeoPoint,
    targets: &[GeoPoint],
    k: usize,
    profile: MobilityProfile,
    direction: crate::NearestDirection,
    configure: impl Fn(&mut crate::RouteOptions),
) -> (usize, usize) {
    use crate::matrix::{MatrixMode, test_mode};
    let mut request = crate::NearestRequest::new(source, targets.to_vec(), k, profile);
    request.direction = direction;
    request.options.max_correlation_distance_m = 60;
    configure(&mut request.options);
    let (sources, cells_to) = match direction {
        crate::NearestDirection::FromSource => (vec![source], targets.to_vec()),
        crate::NearestDirection::ToSource => (targets.to_vec(), vec![source]),
    };
    let mut matrix_request = crate::RouteMatrixRequest::new(sources, cells_to, profile);
    matrix_request.options = request.options.clone();
    test_mode::set(Some(MatrixMode::Rows));
    let full = engine.matrix(matrix_request);
    test_mode::set(None);
    let mut expected = full
        .cells
        .iter()
        .filter(|cell| cell.status == crate::RouteMatrixCellStatus::Reachable)
        .map(|cell| {
            let target = match direction {
                crate::NearestDirection::FromSource => cell.target_index,
                crate::NearestDirection::ToSource => cell.source_index,
            };
            (target, cell.cost.unwrap(), cell.edge_ids.clone())
        })
        .collect::<Vec<_>>();
    expected.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    expected.truncate(k);

    test_mode::set(Some(MatrixMode::Rows));
    let result = engine.nearest(request).unwrap();
    test_mode::set(None);
    let context = format!("{profile:?} {direction:?} k={k} from {source:?}");
    assert_eq!(
        result
            .hits
            .iter()
            .map(|hit| hit.target_index)
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|(target, _, _)| *target)
            .collect::<Vec<_>>(),
        "{context}"
    );
    for (hit, (_, cost, edge_ids)) in result.hits.iter().zip(&expected) {
        assert!(
            (hit.cost - cost).abs() <= 1e-9 * cost.max(1.0),
            "{context}: target {} costs {} against {cost}",
            hit.target_index,
            hit.cost
        );
        assert_eq!(&hit.edge_ids, edge_ids, "{context}");
    }
    (result.visited_edge_count, full.visited_edge_count)
}

/// Nearest targets are the cheapest cells of the matrix row (or column),
/// for every `k`, and a row that stops early examines fewer edges than the
/// full row.
#[test]
fn nearest_targets_are_the_cheapest_matrix_cells_on_grid() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let targets = grid_lattice();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let (mut early, mut full) = (0, 0);
        for source in grid_points() {
            for k in [1, 3, 10, 60] {
                for direction in [
                    crate::NearestDirection::FromSource,
                    crate::NearestDirection::ToSource,
                ] {
                    let (visited, full_visited) = assert_nearest_is_the_cheapest_cells(
                        &compact,
                        source,
                        &targets,
                        k,
                        profile,
                        direction,
                        |_| {},
                    );
                    if k == 1 && direction == crate::NearestDirection::FromSource {
                        early += visited;
                        full += full_visited;
                    }
                }
            }
        }
        assert!(
            early * 4 < full,
            "{profile:?}: nearest visited {early} edges, the full rows {full}"
        );
    }
}

/// With destination-only pockets the cells are the strict matrix's: a
/// target inside the private block is reached as a route to it is, and the
/// others never cross the block, though the relaxed row that bounds the
/// search does.
#[test]
fn nearest_targets_keep_the_matrix_destination_only_semantics() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_with_private_block(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let mut targets = grid_lattice();
    targets.push(GeoPoint::new(0.0023, 0.00465));
    for source in [GeoPoint::new(0.0023, 0.0008), GeoPoint::new(0.0027, 0.0051)] {
        for k in [1, 2, 5, 20, 61] {
            for direction in [
                crate::NearestDirection::FromSource,
                crate::NearestDirection::ToSource,
            ] {
                assert_nearest_is_the_cheapest_cells(
                    &compact,
                    source,
                    &targets,
                    k,
                    MobilityProfile::Wheeled,
                    direction,
                    |options| options.max_correlation_distance_m = 15,
                );
            }
        }
    }
}

/// Discounts, blocked edges and other costing than the stored potentials'
/// change the bounds targets are ranked by, never the answer.
#[test]
fn nearest_targets_under_other_costs_are_the_cheapest_matrix_cells() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let edges = graph
        .graph
        .edge_references()
        .map(|edge| edge.weight().edge_id)
        .collect::<Vec<_>>();
    let targets = grid_lattice();
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for round in 0..6 {
        let mut changed = crate::RouteOptions::default();
        for edge in &edges {
            if next() < [0.05, 0.3][round % 2] {
                if next() < 0.2 {
                    changed.blocked_edge_ids.insert(*edge);
                } else {
                    let multiplier = 0.05 + 1.5 * next();
                    changed.edge_cost_multipliers.insert(*edge, multiplier);
                }
            }
        }
        if round >= 4 {
            changed.costing.top_speed_kph = Some(20.0);
        }
        for source in grid_points().into_iter().take(3) {
            for k in [1, 4, 25] {
                for direction in [
                    crate::NearestDirection::FromSource,
                    crate::NearestDirection::ToSource,
                ] {
                    assert_nearest_is_the_cheapest_cells(
                        &compact,
                        source,
                        &targets,
                        k,
                        MobilityProfile::Wheeled,
                        direction,
                        |options| {
                            *options = crate::RouteOptions {
                                max_correlation_distance_m: options.max_correlation_distance_m,
                                ..changed.clone()
                            };
                        },
                    );
                }
            }
        }
    }
}

#[test]
fn nearest_requests_are_validated() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let source = grid_points()[0];
    let request = |k, targets: Vec<GeoPoint>| {
        compact.nearest(crate::NearestRequest::new(
            source,
            targets,
            k,
            MobilityProfile::Wheeled,
        ))
    };
    for (k, targets) in [(0, grid_points()), (9, grid_points()[..3].to_vec())] {
        assert!(matches!(
            request(k, targets),
            Err(crate::RouteError::InvalidRequest { .. })
        ));
    }
    assert!(matches!(
        request(1, vec![source; crate::limits::MAX_NEAREST_TARGETS + 1]),
        Err(crate::RouteError::RequestTooLarge { .. })
    ));
    // A target off the network is listed, not an error; the source is one.
    let far = GeoPoint::new(0.5, 0.5);
    let result = request(2, vec![far, grid_points()[1], grid_points()[2]]).unwrap();
    assert_eq!(result.no_candidate_target_indexes, vec![0]);
    assert_eq!(result.hits.len(), 2);
    assert!(matches!(
        compact.nearest(crate::NearestRequest::new(
            far,
            grid_points(),
            1,
            MobilityProfile::Wheeled
        )),
        Err(crate::RouteError::NoCandidate { endpoint: "origin" })
    ));
}

/// Stops for trip tests on [`grid_graph`]: [`grid_points`] and two grid
/// nodes.
fn trip_stops() -> Vec<GeoPoint> {
    let mut stops = grid_points();
    stops.push(GeoPoint::new(0.0011, 0.0017));
    stops.push(GeoPoint::new(0.0031, 0.0042));
    stops
}

/// An optimised trip is the cheapest order over the matrix between its
/// stops, found by trying every order, ties to the smallest; its legs are
/// that matrix's cells, and routing through it succeeds. The grid's one-way
/// street makes the matrix asymmetric.
#[test]
fn optimized_trips_are_the_cheapest_orders_over_the_matrix_on_grid() {
    use crate::{OptimizeTripRequest, TripEnd, TripMetric, TripStart};
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let stops = trip_stops();
    let n = stops.len();
    let mut orders = Vec::new();
    let mut permutation = (0..n).collect::<Vec<_>>();
    // Heap's algorithm, then sorted: every order, smallest first.
    fn heap(k: usize, items: &mut [usize], out: &mut Vec<Vec<usize>>) {
        if k <= 1 {
            out.push(items.to_vec());
            return;
        }
        for i in 0..k {
            heap(k - 1, items, out);
            items.swap(if k.is_multiple_of(2) { i } else { 0 }, k - 1);
        }
    }
    heap(n, &mut permutation, &mut orders);
    orders.sort_unstable();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        let matrix = compact.matrix(crate::RouteMatrixRequest::new(
            stops.clone(),
            stops.clone(),
            profile,
        ));
        let cell = |from: usize, to: usize| &matrix.cells[from * n + to];
        assert!(
            matrix
                .cells
                .iter()
                .all(|cell| cell.status == crate::RouteMatrixCellStatus::Reachable),
            "{profile:?}"
        );
        for metric in [
            TripMetric::Cost,
            TripMetric::TimeSeconds,
            TripMetric::DistanceM,
        ] {
            let weight = |from: usize, to: usize| {
                let leg = cell(from, to);
                match metric {
                    TripMetric::Cost => leg.cost,
                    TripMetric::TimeSeconds => leg.duration_s,
                    TripMetric::DistanceM => leg.distance_m,
                }
                .unwrap()
            };
            for start in [TripStart::First, TripStart::Any] {
                for end in [TripEnd::Last, TripEnd::Any, TripEnd::ReturnToStart] {
                    let round = end == TripEnd::ReturnToStart;
                    let total = |order: &[usize]| {
                        let mut total: f64 =
                            order.windows(2).map(|pair| weight(pair[0], pair[1])).sum();
                        if round {
                            total += weight(order[n - 1], order[0]);
                        }
                        total
                    };
                    let allowed = orders
                        .iter()
                        .filter(|order| (start == TripStart::Any && !round) || order[0] == 0)
                        .filter(|order| end != TripEnd::Last || order[n - 1] == n - 1)
                        .collect::<Vec<_>>();
                    let best = allowed
                        .iter()
                        .map(|order| total(order))
                        .fold(f64::INFINITY, f64::min);
                    // Orders whose totals differ by rounding alone (a round
                    // trip and its reverse on two-way streets) tie.
                    let ties = allowed
                        .into_iter()
                        .filter(|order| total(order) - best <= 1e-9 * best.max(1.0))
                        .collect::<Vec<_>>();
                    let mut request = OptimizeTripRequest::new(stops.clone(), profile);
                    request.start = start;
                    request.end = end;
                    request.metric = metric;
                    let result = compact.optimize_trip(request.clone()).unwrap();
                    let context = format!("{profile:?} {metric:?} {start:?} {end:?}");
                    assert!(
                        ties.contains(&&result.order),
                        "{context}: {:?} weighs {} against {best} for {:?}",
                        result.order,
                        total(&result.order),
                        ties[0]
                    );
                    assert_eq!(result.stop_count, n);
                    assert_eq!(result.legs.len(), if round { n } else { n - 1 });
                    for leg in &result.legs {
                        let expected = cell(leg.from_index, leg.to_index);
                        assert_eq!(Some(leg.cost), expected.cost, "{context}");
                        assert_eq!(Some(leg.duration_s), expected.duration_s, "{context}");
                        assert_eq!(Some(leg.distance_m), expected.distance_m, "{context}");
                        assert_eq!(leg.edge_ids, expected.edge_ids, "{context}");
                    }
                    let cost: f64 = result.legs.iter().map(|leg| leg.cost).sum();
                    assert_eq!(result.cost, cost, "{context}");

                    let route = request.route_request(&result);
                    assert_eq!(route.locations.len(), if round { n + 1 } else { n });
                    assert_eq!(route.locations[0].point, stops[result.order[0]]);
                    if metric == TripMetric::Cost && profile == MobilityProfile::Wheeled {
                        compact.route(route).unwrap();
                    }
                }
            }
        }
    }
}

#[test]
fn optimized_trip_requests_are_validated() {
    use crate::{OptimizeTripRequest, RouteError, TripEnd};
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let request = |stops: Vec<GeoPoint>| {
        compact.optimize_trip(OptimizeTripRequest::new(stops, MobilityProfile::Wheeled))
    };
    assert!(matches!(
        request(grid_points()[..1].to_vec()),
        Err(RouteError::InvalidRequest { .. })
    ));
    assert!(matches!(
        request(vec![grid_points()[0]; crate::limits::MAX_TRIP_STOPS + 1]),
        Err(RouteError::RequestTooLarge { .. })
    ));
    assert!(matches!(
        request(vec![grid_points()[0], GeoPoint::new(f64::NAN, 0.0)]),
        Err(RouteError::InvalidRequest { .. })
    ));
    let mut stops = grid_points();
    stops.insert(2, GeoPoint::new(0.5, 0.5));
    assert!(matches!(
        request(stops),
        Err(RouteError::NoCandidate { endpoint: "stop" })
    ));
    // Twelve stops, the limit, solve; two stops at the same place too.
    let mut stops = trip_stops();
    stops.extend(grid_points()[..4].iter().copied());
    assert_eq!(stops.len(), crate::limits::MAX_TRIP_STOPS);
    let mut twelve = OptimizeTripRequest::new(stops, MobilityProfile::Wheeled);
    twelve.end = TripEnd::ReturnToStart;
    twelve.include_edge_ids = false;
    let result = compact.optimize_trip(twelve).unwrap();
    let mut order = result.order.clone();
    order.sort_unstable();
    assert_eq!(
        order,
        (0..crate::limits::MAX_TRIP_STOPS).collect::<Vec<_>>()
    );
    assert_eq!(result.order[0], 0);
    assert!(result.legs.iter().all(|leg| leg.edge_ids.is_empty()));
}

/// A target no source can reach in a strict pass (ringed by destination-only
/// ways) leaves the strict rows instead of making each flood the grid; every
/// cell is the one the flooding rows gave.
#[test]
fn matrix_rows_skip_targets_their_sources_cannot_reach() {
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let reader = persist(&grid_with_private_ring(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    // Target 0 is inside the ring, the sources outside it.
    let sources = grid_points()[1..].to_vec();
    let targets = grid_points();
    let run = |keep| {
        test_mode::set(Some(MatrixMode::Rows));
        test_mode::set_keep_unreachable_targets(keep);
        let result = matrix(
            &compact,
            sources.clone(),
            targets.clone(),
            MobilityProfile::Wheeled,
        );
        test_mode::set_keep_unreachable_targets(false);
        test_mode::set(None);
        result
    };
    let (skipped, kept) = (run(false), run(true));
    assert_eq!(skipped.cells, kept.cells);
    assert!(
        skipped
            .cells
            .iter()
            .all(|cell| cell.status == crate::RouteMatrixCellStatus::Reachable)
    );
    assert!(skipped.visited_edge_count < kept.visited_edge_count);
}

/// A drive between the block's two sides goes around it (row 2 is the
/// primary road through it); emergency vehicles, and a SAR request whose
/// `legal_access` names `private`, go straight on.
#[test]
fn a_through_drive_avoids_a_destination_only_block() {
    let dir = tempdir().unwrap();
    let graph = grid_with_private_block();
    let private = [
        ((2, 2), (2, 3)),
        ((2, 3), (2, 2)),
        ((2, 3), (2, 4)),
        ((2, 4), (2, 3)),
    ]
    .map(|(from, to)| grid_edge(&graph, from, to));
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let (west, east) = (GeoPoint::new(0.0023, 0.0008), GeoPoint::new(0.0027, 0.0051));
    let crosses = |engine: &dyn Router, profile, sar: Option<&str>| {
        route(engine, west, east, profile, |request| {
            request.options.max_correlation_distance_m = 15;
            request.options.sar = sar.map(sar_option);
        })
        .unwrap()
        .edge_ids
        .iter()
        .any(|edge| private.contains(edge))
    };
    let lifted = r#"{"relaxations":{"legal_access":{}}}"#;
    let military = r#"{"relaxations":{"legal_access":{"values":["military"]}}}"#;
    for engine in [&oracle as &dyn Router, &compact] {
        assert!(!crosses(engine, MobilityProfile::Wheeled, None));
        assert!(!crosses(engine, MobilityProfile::Tracked, None));
        assert!(crosses(engine, MobilityProfile::Emergency, None));
        assert!(crosses(engine, MobilityProfile::Wheeled, Some(lifted)));
        assert!(!crosses(engine, MobilityProfile::Wheeled, Some(military)));
    }
}

/// A matrix cell crosses no destination-only pocket but its own two
/// points', as a route between them does: with a target inside the block,
/// the drive between its two sides still goes around it, and the target
/// inside is reached (matrices used to open every point's pocket for every
/// cell).
#[test]
fn matrix_cells_cross_no_pocket_of_another_point() {
    use crate::matrix::{MatrixMode, test_mode};
    let dir = tempdir().unwrap();
    let graph = grid_with_private_block();
    let private = [
        ((2, 2), (2, 3)),
        ((2, 3), (2, 2)),
        ((2, 3), (2, 4)),
        ((2, 4), (2, 3)),
    ]
    .map(|(from, to)| grid_edge(&graph, from, to));
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let (west, east) = (GeoPoint::new(0.0023, 0.0008), GeoPoint::new(0.0027, 0.0051));
    let inside = GeoPoint::new(0.0023, 0.00465);
    for (name, engine) in [("reference", &oracle as &dyn Router), ("compact", &compact)] {
        let around = route(engine, west, east, MobilityProfile::Wheeled, |request| {
            request.options.max_correlation_distance_m = 15;
        })
        .unwrap();
        assert!(!around.edge_ids.iter().any(|edge| private.contains(edge)));
        for mode in [MatrixMode::Pairwise, MatrixMode::Rows] {
            let context = format!("{name} {mode:?}");
            let mut request = crate::RouteMatrixRequest::new(
                vec![west],
                vec![east, inside],
                MobilityProfile::Wheeled,
            );
            request.options.max_correlation_distance_m = 15;
            test_mode::set(Some(mode));
            let result = engine.matrix(request.clone());
            // Without edge ids the pocket check still sees the paths (the
            // reference engine always returns them).
            request.include_edge_ids = false;
            let bare = engine.matrix(request);
            test_mode::set(None);
            for (bare, full) in bare.cells.iter().zip(&result.cells) {
                if name == "reference" {
                    break;
                }
                let full = crate::RouteMatrixCell {
                    edge_ids: Vec::new(),
                    ..full.clone()
                };
                assert_eq!(*bare, full, "{context}");
            }
            let [across, into] = &result.cells[..] else {
                panic!("{context}: {result:?}");
            };
            assert_eq!(
                across.status,
                crate::RouteMatrixCellStatus::Reachable,
                "{context}"
            );
            assert!(
                !across.edge_ids.iter().any(|edge| private.contains(edge)),
                "{context}: {across:?}"
            );
            let cost = across.cost.unwrap();
            assert!(
                (cost - around.cost).abs() <= 1e-3 * around.cost,
                "{context}: matrix {cost} vs route {}",
                around.cost
            );
            assert_eq!(
                into.status,
                crate::RouteMatrixCellStatus::Reachable,
                "{context}"
            );
        }
    }
}

fn budget_failures(result: &crate::RouteMatrixResult) -> Vec<(usize, usize)> {
    result
        .cells
        .iter()
        .filter(|cell| cell.failure_reason.as_deref() == Some("search_budget_exceeded"))
        .map(|cell| (cell.source_index, cell.target_index))
        .collect()
}

/// `max_visited_edge_count` bounds each search: a pairwise cell's search,
/// and a source row's shared expansion in one-to-many mode. A search's count
/// is what the same search reports as a one-cell or one-row matrix.
#[test]
fn matrix_budget_bounds_each_search() {
    let dir = tempdir().unwrap();
    let reader = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let profile = MobilityProfile::Wheeled;
    let points = grid_points();

    // Pairwise: one search per cell.
    let cell_counts = points
        .iter()
        .map(|source| {
            points
                .iter()
                .map(|target| {
                    budget_matrix(&compact, &[*source], &[*target], profile, None)
                        .visited_edge_count
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let largest = cell_counts.iter().flatten().copied().max().unwrap();
    let unbounded = budget_matrix(&compact, &points, &points, profile, None);
    let at_largest = budget_matrix(&compact, &points, &points, profile, Some(largest));
    assert_eq!(unbounded.cells, at_largest.cells);
    // Far below what the whole matrix visits: the budget is not shared.
    assert!(unbounded.visited_edge_count > 2 * largest);
    let tight = budget_matrix(&compact, &points, &points, profile, Some(largest - 1));
    let over = (0..points.len())
        .flat_map(|source| (0..points.len()).map(move |target| (source, target)))
        .filter(|(source, target)| cell_counts[*source][*target] == largest)
        .collect::<Vec<_>>();
    // A cell over budget fails, or keeps the best path its search had found
    // (never cheaper than the exact cell); every other cell is exact.
    let failures = budget_failures(&tight);
    assert!(
        failures.iter().all(|cell| over.contains(cell)),
        "{failures:?}"
    );
    for (exact, bounded) in unbounded.cells.iter().zip(&tight.cells) {
        let cell = (bounded.source_index, bounded.target_index);
        if !over.contains(&cell) {
            assert_eq!(exact, bounded, "{cell:?}");
        } else if let (Some(exact), Some(bounded)) = (exact.cost, bounded.cost) {
            assert!(bounded >= exact - 1e-9, "{cell:?}: {bounded} < {exact}");
        }
    }
    // Each search stops at its first edge over budget.
    let capped = |counts: &mut dyn Iterator<Item = usize>, budget: usize| {
        counts.map(|count| count.min(budget + 1)).sum::<usize>()
    };
    assert_eq!(
        tight.visited_edge_count,
        capped(&mut cell_counts.iter().flatten().copied(), largest - 1)
    );

    // Rows: one shared expansion per source (forced: the pairwise cut-off
    // depends on whether CCH potentials bound the cells).
    crate::matrix::test_mode::set(Some(crate::matrix::MatrixMode::Rows));
    let sources = &points[..3];
    for (name, engine, targets) in [("compact", &compact, many_grid_targets())] {
        let row_counts = sources
            .iter()
            .map(|source| {
                budget_matrix(engine, &[*source], &targets, profile, None).visited_edge_count
            })
            .collect::<Vec<_>>();
        let largest = *row_counts.iter().max().unwrap();
        let unbounded = budget_matrix(engine, sources, &targets, profile, None);
        let at_largest = budget_matrix(engine, sources, &targets, profile, Some(largest));
        assert_eq!(unbounded.cells, at_largest.cells, "{name}");
        assert!(unbounded.visited_edge_count > largest, "{name}");

        // Rows under budget are untouched; the others stop at budget + 1.
        let budget = largest - 1;
        let tight = budget_matrix(engine, sources, &targets, profile, Some(budget));
        assert_eq!(
            tight.visited_edge_count,
            capped(&mut row_counts.iter().copied(), budget),
            "{name}"
        );
        for (unbounded, tight) in unbounded.cells.iter().zip(&tight.cells) {
            if row_counts[unbounded.source_index] <= budget {
                assert_eq!(unbounded, tight, "{name}");
            }
        }

        // A budget every row exceeds: each row still gets all of it.
        let budget = row_counts.iter().min().unwrap() / 2;
        let small = budget_matrix(engine, sources, &targets, profile, Some(budget));
        assert_eq!(
            small.visited_edge_count,
            sources.len() * (budget + 1),
            "{name}"
        );
        for source in 0..sources.len() {
            let row = &small.cells[source * targets.len()..(source + 1) * targets.len()];
            // A stopped row keeps what it had reached (a compact row may
            // already hold a path to every target, just not proven shortest).
            assert!(
                row.iter().any(|cell| cell.cost.is_some()),
                "{name}: row {source} found nothing"
            );
        }
    }
    crate::matrix::test_mode::set(None);
}

/// Distances to one node, computed along the edges that meet there, differ in
/// their last bits: the candidates cost the same to approach.
#[test]
fn approach_costs_ignore_rounding() {
    use super::search::approach_cost_of;
    let nearest = 23.727_118_976_459_74;
    let (a, b) = (23.899_387_633_634_152, 23.899_387_633_634_156);
    assert_ne!(a, b);
    assert_eq!(approach_cost_of(a - nearest), approach_cost_of(b - nearest));
    assert_eq!(approach_cost_of(b - a), 0.0);
    assert!(approach_cost_of(0.01) > 0.0);
    assert!(approach_cost_of(0.02) > approach_cost_of(0.01));
}
