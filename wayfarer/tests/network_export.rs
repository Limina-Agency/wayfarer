//! The network export (`wayfarer::network`) on the Monaco fixture: every
//! edge once, with what routing sees; an island in the components; the
//! streamed formats; the box.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use wayfarer::network::{
    NetworkExportFormat, NetworkExportRequest, NetworkLayer, NetworkReachability,
    NetworkRestrictionKind,
};
use wayfarer::{GeoPoint, MobilityProfile, RouteRequest, RoutingEngine};
use wayfarer_compiler::{AttributeGroups, CancelToken, CompileRequest, compile};

/// Monaco compiled once, plain and with every attribute group (the
/// directory lives as long as the test process).
fn packages() -> (&'static Path, &'static Path) {
    static PACKAGES: OnceLock<(tempfile::TempDir, PathBuf, PathBuf)> = OnceLock::new();
    let (_, plain, attributes) = PACKAGES.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let plain = dir.path().join("monaco.mrt");
        compile(
            &CompileRequest::new(&pbf, &plain).country("MC"),
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        let attributes = dir.path().join("monaco-attributes.mrt");
        compile(
            &CompileRequest::new(&pbf, &attributes)
                .country("MC")
                .attribute_groups(AttributeGroups::ALL),
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        (dir, plain, attributes)
    });
    (plain, attributes)
}

fn engine() -> RoutingEngine {
    RoutingEngine::open(packages().0).unwrap()
}

fn written(engine: &RoutingEngine, request: &NetworkExportRequest) -> String {
    let mut out = Vec::new();
    engine.write_network(request, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn every_edge_once_with_routing_profiles() {
    let engine = engine();
    let request = NetworkExportRequest::new();
    let edges = engine.network_edges(&request).unwrap();
    assert_eq!(
        edges.profiles(),
        [
            MobilityProfile::Wheeled,
            MobilityProfile::Tracked,
            MobilityProfile::Emergency,
            MobilityProfile::OnFoot,
            MobilityProfile::Legged,
        ]
    );
    let edges = edges.collect::<Vec<_>>();
    assert_eq!(edges.len(), engine.package().counts().edge_count);
    let ids = edges
        .iter()
        .map(|edge| edge.edge_id)
        .collect::<BTreeSet<_>>();
    assert_eq!(ids.len(), edges.len());
    for edge in &edges {
        assert!(edge.geometry.len() >= 2, "edge {} has a line", edge.edge_id);
        assert!(edge.length_m >= 0.0);
        if let Some(back) = edge.opposing_edge_id {
            assert!(ids.contains(&back));
        }
        for profile in &edge.profiles {
            assert_eq!(profile.access, profile.duration_s.is_some());
            assert!(!profile.oneway || profile.access);
        }
    }
    // One-way flags agree with the opposing edge's access.
    let by_id = edges
        .iter()
        .map(|edge| (edge.edge_id, edge))
        .collect::<BTreeMap<_, _>>();
    for edge in &edges {
        for (slot, profile) in edge.profiles.iter().enumerate() {
            let back = edge
                .opposing_edge_id
                .and_then(|back| by_id.get(&back))
                .is_some_and(|back| back.profiles[slot].access);
            assert_eq!(profile.oneway, profile.access && !back);
        }
    }
    // Cars use fewer edges than walkers, and some streets are one-way.
    let usable = |slot: usize| {
        edges
            .iter()
            .filter(|edge| edge.profiles[slot].access)
            .count()
    };
    assert!(usable(0) < usable(3));
    assert!(edges.iter().any(|edge| edge.profiles[0].oneway));
    assert!(edges.iter().any(|edge| edge.osm_way_id.is_some()));
    assert!(edges.iter().any(|edge| edge.from_osm_node_id.is_some()));
    assert!(edges.iter().any(|edge| edge.name.is_some()));
}

#[test]
fn a_routes_edges_appear_with_its_access_and_times() {
    let engine = engine();
    for profile in [
        MobilityProfile::Wheeled,
        MobilityProfile::OnFoot,
        MobilityProfile::Tracked,
    ] {
        let route = engine
            .route(RouteRequest::new(
                GeoPoint::new(43.7397, 7.4275),
                GeoPoint::new(43.7290, 7.4160),
                profile,
            ))
            .unwrap();
        let request = NetworkExportRequest::new().with_profile(profile);
        let edges = engine
            .network_edges(&request)
            .unwrap()
            .map(|edge| (edge.edge_id, edge))
            .collect::<BTreeMap<_, _>>();
        let attributions = &route.edge_attributions;
        assert!(attributions.len() > 4);
        // The first and last edges are partly traversed.
        for attribution in &attributions[1..attributions.len() - 1] {
            let edge = &edges[&attribution.edge_id];
            let seen = &edge.profiles[0];
            assert!(seen.access, "{profile:?} used edge {}", edge.edge_id);
            let duration = seen.duration_s.unwrap();
            assert!(
                (duration - attribution.duration_s).abs() <= 1e-3 * duration.max(1.0),
                "{profile:?} edge {}: {duration} s exported, {} s routed",
                edge.edge_id,
                attribution.duration_s
            );
            assert!((edge.length_m - attribution.distance_m).abs() < 0.01);
            assert_eq!(edge.road_class, attribution.road_type);
        }
    }
}

#[test]
fn a_known_island_is_a_component() {
    let engine = engine();
    let request = NetworkExportRequest::new()
        .with_profile(MobilityProfile::Wheeled)
        .with_layers([NetworkLayer::Components, NetworkLayer::Unreachable]);
    let connectivity = engine.network_connectivity(&request).unwrap();
    assert_eq!(connectivity.len(), 1);
    let wheeled = &connectivity[0];
    let main = wheeled.main_component.as_ref().unwrap();
    assert_eq!(main.id, 0);
    assert!(main.edge_ids.is_empty());
    assert!(
        wheeled
            .components
            .iter()
            .all(|c| c.edge_count <= main.edge_count)
    );
    // A parking area's aisles (OSM ways 839928273-78) are joined to each
    // other and to no public road.
    let island = wheeled
        .components
        .iter()
        .find(|component| component.osm_way_ids.contains(&839_928_278))
        .expect("the parking island is a component");
    assert!(island.edge_count >= 6 && island.node_count >= 4);
    for edge_id in &island.edge_ids {
        let unreachable = wheeled
            .unreachable
            .iter()
            .find(|edge| edge.edge_id == *edge_id)
            .expect("an island edge is unreachable");
        assert_eq!(unreachable.reachability, NetworkReachability::Isolated);
        assert_eq!(unreachable.component_id, Some(island.id));
    }
    // The usable count is the edges layer's.
    let usable = wheeled.usable_edge_count;
    assert_eq!(
        usable,
        engine
            .network_edges(&request)
            .unwrap()
            .filter(|edge| edge.profiles[0].access)
            .count()
    );
    // The layer draws it.
    let text = written(
        &engine,
        &request.clone().with_layers([NetworkLayer::Components]),
    );
    let collection: serde_json::Value = serde_json::from_str(&text).unwrap();
    let features = collection["features"].as_array().unwrap();
    assert_eq!(features.len(), wheeled.components.len());
    assert!(features.iter().any(|feature| {
        feature["properties"]["osmWayIds"]
            .as_str()
            .unwrap()
            .contains("839928278")
            && feature["geometry"]["type"] == "MultiLineString"
    }));
}

#[test]
fn restrictions_are_listed_and_checked() {
    let engine = engine();
    let request = NetworkExportRequest::new().with_layer(NetworkLayer::Restrictions);
    let restrictions = engine.network_restrictions(&request).unwrap();
    let turns = restrictions
        .iter()
        .filter(|r| r.kind == NetworkRestrictionKind::Turn)
        .collect::<Vec<_>>();
    assert!(!turns.is_empty());
    for turn in &turns {
        assert_eq!(turn.edge_ids.len(), 2);
        assert!(turn.geometry.len() >= 2);
        assert!(!turn.profiles.is_empty());
        // A turn's junction joins its two edges.
        assert!(turn.via_osm_node_id.is_some());
    }
    assert!(
        restrictions
            .iter()
            .any(|r| r.kind == NetworkRestrictionKind::Conditional && !r.conditions.is_empty())
    );
    // A restriction for walkers only would name no turn restriction (they
    // don't apply to pedestrians).
    let walkers = engine
        .network_restrictions(&request.clone().with_profile(MobilityProfile::OnFoot))
        .unwrap();
    assert!(
        walkers
            .iter()
            .all(|r| r.kind == NetworkRestrictionKind::Conditional)
    );
}

#[test]
fn streamed_formats_are_valid() {
    let engine = engine();
    let count = engine.package().counts().edge_count;

    let seq = written(
        &engine,
        &NetworkExportRequest::new().with_format(NetworkExportFormat::Geojsonseq),
    );
    let records = seq.split('\u{1e}').collect::<Vec<_>>();
    assert_eq!(records[0], "", "every record starts with RS");
    assert_eq!(records.len() - 1, count);
    for record in &records[1..] {
        assert!(record.ends_with('\n') && !record.trim_end().contains('\n'));
        let feature: serde_json::Value = serde_json::from_str(record).unwrap();
        assert_eq!(feature["type"], "Feature");
        assert_eq!(feature["geometry"]["type"], "LineString");
    }

    let lines = written(
        &engine,
        &NetworkExportRequest::new().with_format(NetworkExportFormat::Geojsonl),
    );
    assert_eq!(lines.lines().count(), count);
    assert!(!lines.contains('\u{1e}'));

    let csv = written(
        &engine,
        &NetworkExportRequest::new()
            .with_format(NetworkExportFormat::Csv)
            .with_profile(MobilityProfile::Wheeled),
    );
    let rows = parse_csv(&csv);
    assert_eq!(rows.len(), count + 1);
    let header = &rows[0];
    assert_eq!(header[0], "WKT");
    assert!(header.contains(&"wheeledSpeedKph".to_string()));
    let speed = header.iter().position(|c| c == "wheeledSpeedKph").unwrap();
    for row in &rows[1..] {
        assert_eq!(row.len(), header.len());
        assert!(row[0].starts_with("LINESTRING ("));
        if !row[speed].is_empty() {
            assert!(row[speed].parse::<f64>().unwrap() > 0.0);
        }
    }

    // Several layers: one collection whose features say their layer; CSV
    // refuses.
    let all = written(
        &engine,
        &NetworkExportRequest::new().with_layers(NetworkLayer::ALL),
    );
    let collection: serde_json::Value = serde_json::from_str(&all).unwrap();
    let layers = collection["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|feature| {
            feature["properties"]["networkLayer"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(layers.len(), 4);
    assert!(
        engine
            .write_network(
                &NetworkExportRequest::new()
                    .with_layers(NetworkLayer::ALL)
                    .with_format(NetworkExportFormat::Csv),
                &mut Vec::new(),
            )
            .is_err()
    );
}

#[test]
fn the_box_keeps_the_edges_that_meet_it() {
    let engine = engine();
    let [min_lng, min_lat, max_lng, max_lat] = [7.418, 43.730, 7.425, 43.736];
    let inside = engine
        .network_edges(&NetworkExportRequest::new().with_bbox(min_lng, min_lat, max_lng, max_lat))
        .unwrap()
        .map(|edge| edge.edge_id)
        .collect::<BTreeSet<_>>();
    let meets = |points: &[GeoPoint]| {
        points.windows(2).any(|pair| {
            wayfarer_package::request::segment_meets_box(
                pair[0],
                pair[1],
                (min_lat, min_lng, max_lat, max_lng),
            )
        })
    };
    let expected = engine
        .network_edges(&NetworkExportRequest::new())
        .unwrap()
        .filter(|edge| meets(&edge.geometry))
        .map(|edge| edge.edge_id)
        .collect::<BTreeSet<_>>();
    assert!(!inside.is_empty() && inside.len() < engine.package().counts().edge_count);
    assert_eq!(inside, expected);

    // The diagnostics too.
    let request = NetworkExportRequest::new()
        .with_bbox(min_lng, min_lat, max_lng, max_lat)
        .with_layer(NetworkLayer::Unreachable);
    for profile in engine.network_connectivity(&request).unwrap() {
        assert!(
            profile
                .unreachable
                .iter()
                .all(|edge| inside.contains(&edge.edge_id))
        );
    }
    assert!(
        engine
            .network_edges(&NetworkExportRequest::new().with_bbox(1.0, 2.0, 0.0, 3.0))
            .is_err()
    );
}

#[test]
fn attribute_groups_add_their_profiles() {
    let attributes = RoutingEngine::open(packages().1).unwrap();
    let edges = attributes
        .network_edges(&NetworkExportRequest::new())
        .unwrap();
    let profiles = edges.profiles();
    assert!(profiles.contains(&MobilityProfile::Bicycle));
    assert!(profiles.contains(&MobilityProfile::Truck));
    let plain = engine();
    assert!(
        plain
            .network_edges(&NetworkExportRequest::new().with_profile(MobilityProfile::Bicycle))
            .is_err()
    );
}

#[test]
fn exports_to_files_per_layer() {
    let engine = engine();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("network.csv");
    let summary = engine
        .export_network_to_path(
            &NetworkExportRequest::new()
                .with_layers([NetworkLayer::Edges, NetworkLayer::Restrictions])
                .with_format(NetworkExportFormat::Csv),
            &path,
        )
        .unwrap();
    assert_eq!(summary.layers.len(), 2);
    for (layer, name) in summary
        .layers
        .iter()
        .zip(["network-edges.csv", "network-restrictions.csv"])
    {
        let file = dir.path().join(name);
        assert_eq!(layer.path.as_deref(), Some(file.to_str().unwrap()));
        let rows = parse_csv(&std::fs::read_to_string(&file).unwrap());
        assert_eq!(rows.len() as u64, layer.feature_count + 1);
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

/// RFC 4180 rows: quoted fields may hold commas, quotes (doubled) and line
/// breaks.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match (quoted, ch) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            (true, '"') => quoted = false,
            (true, ch) => field.push(ch),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, ch) => field.push(ch),
        }
    }
    assert!(
        field.is_empty() && row.is_empty(),
        "the last row ends with a line break"
    );
    rows
}
