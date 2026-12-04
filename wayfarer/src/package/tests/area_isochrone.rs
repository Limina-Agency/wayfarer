//! Area isochrones (polygon reachability) against the reference oracle and
//! by their properties: the area's roads start at zero, a larger area
//! reaches at least as far, and an area over the whole grid reaches every
//! road at once.

use super::*;
use crate::{
    RouteAreaIsochroneRequest, RouteAreaIsochroneResult, RouteError, RouteIsochroneDirection,
    RouteIsochroneOrder,
};

const PROFILES: [(MobilityProfile, [f64; 3]); 2] = [
    (MobilityProfile::Wheeled, [20.0, 45.0, 90.0]),
    (MobilityProfile::OnFoot, [60.0, 150.0, 300.0]),
];

const DIRECTIONS: [RouteIsochroneDirection; 2] = [
    RouteIsochroneDirection::Forward,
    RouteIsochroneDirection::Reverse,
];

/// An axis-aligned rectangle as a closed ring.
fn rectangle(south: f64, west: f64, north: f64, east: f64) -> Vec<GeoPoint> {
    vec![
        GeoPoint::new(south, west),
        GeoPoint::new(south, east),
        GeoPoint::new(north, east),
        GeoPoint::new(north, west),
        GeoPoint::new(south, west),
    ]
}

/// A small square around grid node (2, 2): stretches of its four streets.
fn around_a_node() -> Vec<GeoPoint> {
    rectangle(0.0020, 0.0026, 0.0026, 0.0032)
}

/// A rectangle holding the street between grid nodes (2, 1) and (2, 2)
/// whole, and stretches of the streets leaving them.
fn around_a_street() -> Vec<GeoPoint> {
    rectangle(0.0020, 0.0012, 0.0026, 0.0034)
}

/// A triangle across the grid, open (no closing point), that crosses
/// streets at angles and holds some whole.
fn triangle() -> Vec<GeoPoint> {
    vec![
        GeoPoint::new(0.0005, 0.0005),
        GeoPoint::new(0.0040, 0.0010),
        GeoPoint::new(0.0015, 0.0045),
    ]
}

/// A concave ring (a U) that a street leaves and enters again.
fn concave() -> Vec<GeoPoint> {
    vec![
        GeoPoint::new(0.0018, 0.0005),
        GeoPoint::new(0.0018, 0.0046),
        GeoPoint::new(0.0036, 0.0046),
        GeoPoint::new(0.0036, 0.0038),
        GeoPoint::new(0.0026, 0.0038),
        GeoPoint::new(0.0026, 0.0012),
        GeoPoint::new(0.0036, 0.0012),
        GeoPoint::new(0.0036, 0.0005),
    ]
}

fn area_request(
    area: Vec<GeoPoint>,
    profile: MobilityProfile,
    limits: [f64; 3],
    direction: RouteIsochroneDirection,
) -> RouteAreaIsochroneRequest {
    let point = grid_isochrone_request(profile, limits);
    let mut request = RouteAreaIsochroneRequest::new(area, profile, point.contours);
    request.direction = direction;
    request
}

fn bucket_edges(result: &RouteAreaIsochroneResult) -> Vec<std::collections::BTreeSet<u64>> {
    result
        .buckets
        .iter()
        .map(|bucket| bucket.edge_ids.iter().copied().collect())
        .collect()
}

/// Area isochrones forward and reverse, by cost and by time, with and
/// without per-edge options, match the reference running the same seeds;
/// reverse is not forward (the grid has a one-way street).
#[test]
fn area_isochrones_match_the_reference_on_the_grid() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let areas = [around_a_node(), around_a_street(), triangle(), concave()];
    let mut compared = 0;
    for (profile, limits) in PROFILES {
        for (index, area) in areas.iter().enumerate() {
            for order in [RouteIsochroneOrder::Cost, RouteIsochroneOrder::Time] {
                for per_edge in [false, true] {
                    let mut results = Vec::new();
                    for direction in DIRECTIONS {
                        let mut request = area_request(area.clone(), profile, limits, direction);
                        request.order = order;
                        if per_edge {
                            apply_per_edge_options(&graph, &mut request.options);
                        }
                        let context = format!(
                            "{profile:?} area {index} {order:?} per-edge {per_edge} {direction:?}"
                        );
                        let expected = oracle.area_isochrone(request.clone()).unwrap();
                        let actual = compact.area_isochrone(request).unwrap();
                        assert_eq!(
                            expected.area_edge_count, actual.area_edge_count,
                            "{context}"
                        );
                        assert!(actual.area_edge_count > 0, "{context}");
                        assert!(!actual.truncated, "{context}");
                        assert_bucket_parity(&expected.buckets, &actual.buckets, &context);
                        results.push(actual);
                        compared += 1;
                    }
                    assert_ne!(results[0].buckets, results[1].buckets);
                }
            }
        }
    }
    assert_eq!(compared, 64);
}

/// A street wholly inside the area is in every bucket, both ways and in
/// both directions; with polygons, every bucket's polygon covers it.
#[test]
fn area_isochrones_reach_the_area_roads_at_zero() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let inside = [
        grid_edge(&graph, (2, 1), (2, 2)),
        grid_edge(&graph, (2, 2), (2, 1)),
    ];
    for (profile, limits) in PROFILES {
        for direction in DIRECTIONS {
            let mut request = area_request(around_a_street(), profile, limits, direction);
            request.contours = vec![crate::RouteIsochroneContour {
                contour: 1.0,
                metric: crate::RouteIsochroneMetric::TimeSeconds,
            }];
            request.polygons = Some(Default::default());
            let result = compact.area_isochrone(request).unwrap();
            let bucket = &result.buckets[0];
            for edge in inside {
                assert!(
                    bucket.edge_ids.contains(&edge),
                    "{profile:?} {direction:?} {edge}"
                );
            }
            assert!(bucket.polygon.is_some(), "{profile:?} {direction:?}");
            assert!(result.polygons.is_some());
        }
    }
}

/// An area inside another reaches no edge the larger one does not, in
/// every bucket.
#[test]
fn larger_areas_reach_at_least_as_far() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    for (profile, limits) in PROFILES {
        for direction in DIRECTIONS {
            let small = compact
                .area_isochrone(area_request(around_a_node(), profile, limits, direction))
                .unwrap();
            let large = compact
                .area_isochrone(area_request(around_a_street(), profile, limits, direction))
                .unwrap();
            assert!(large.area_edge_count > small.area_edge_count);
            for (small, large) in bucket_edges(&small).iter().zip(&bucket_edges(&large)) {
                assert!(small.is_subset(large), "{profile:?} {direction:?}");
            }
        }
    }
}

/// An area over the whole grid seeds every road the profile may use: every
/// bucket holds all of them and no boundary fragment.
#[test]
fn an_area_over_the_whole_grid_reaches_every_road_at_once() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (oracle, compact) = engines(&reader);
    let whole = rectangle(-0.001, -0.001, 0.0055, 0.0062);
    for (profile, limits) in PROFILES {
        for direction in DIRECTIONS {
            let request = area_request(whole.clone(), profile, limits, direction);
            let result = compact.area_isochrone(request.clone()).unwrap();
            let edges = bucket_edges(&result);
            for bucket in &edges {
                assert_eq!(bucket.len(), result.area_edge_count, "{profile:?}");
                assert_eq!(bucket, &edges[0]);
            }
            assert!(
                result
                    .buckets
                    .iter()
                    .all(|bucket| bucket.boundary_fragments.is_empty())
            );
            let expected = oracle.area_isochrone(request).unwrap();
            assert_bucket_parity(&expected.buckets, &result.buckets, "whole grid");
        }
    }
}

/// Areas that are not areas, too large, or that no road enters are refused.
#[test]
fn area_isochrones_refuse_bad_areas() {
    let dir = tempdir().unwrap();
    let graph = grid_graph();
    let reader = persist(&graph, &dir.path().join("grid.mrt"));
    let (_, compact) = engines(&reader);
    let (profile, limits) = PROFILES[0];
    let refused = |area: Vec<GeoPoint>| {
        compact
            .area_isochrone(area_request(
                area,
                profile,
                limits,
                RouteIsochroneDirection::Reverse,
            ))
            .unwrap_err()
    };
    let invalid = RouteError::InvalidRequest {
        reason: "isochrone area",
    };
    assert_eq!(refused(Vec::new()), invalid);
    assert_eq!(refused(triangle()[..2].to_vec()), invalid);
    // Collinear points span no area.
    assert_eq!(
        refused(vec![
            GeoPoint::new(0.001, 0.001),
            GeoPoint::new(0.002, 0.002),
            GeoPoint::new(0.003, 0.003),
        ]),
        invalid
    );
    let mut bad = triangle();
    bad[1] = GeoPoint::new(f64::NAN, 0.0);
    assert_eq!(refused(bad), invalid);
    let too_many = (0..=crate::limits::MAX_REQUEST_DYNAMIC_GEOMETRY_POINTS)
        .map(|index| {
            let angle = index as f64 * 0.001;
            GeoPoint::new(0.002 + 0.001 * angle.sin(), 0.002 + 0.001 * angle.cos())
        })
        .collect();
    assert!(matches!(
        refused(too_many),
        RouteError::RequestTooLarge { .. }
    ));
    // Inside a block, between streets.
    assert_eq!(
        refused(rectangle(0.0013, 0.0019, 0.0021, 0.0027)),
        RouteError::NoCandidate { endpoint: "area" }
    );
}
