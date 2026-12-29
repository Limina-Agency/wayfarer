//! Automatic legs (FEAT-X1b, `crate::trip::auto_leg`).

use super::access_legs::{barrier_graph, block_points};
use super::sar_stage0::large_grid_graph;
use super::*;
use crate::access::{AccessPricerHandle, AccessQuery, RouteOffNetworkOptions};
use crate::{
    RouteAlternatives, RouteFailure, RouteLegChoice, RouteLegChoiceReason as Reason, RouteLegMode,
    RouteOverlay, RouteOverlayGeometryKind, RouteOverlayPolicy, RouteRequest, RouteResult,
    RouteSegment,
};

const ON_FOOT: MobilityProfile = MobilityProfile::OnFoot;

/// Two points of one 200 m block of the large grid, 157 m apart, each 44 m
/// from two of its roads: straight across is much shorter than round.
const IN_BLOCK: [GeoPoint; 2] = [
    GeoPoint {
        lat: 0.0004,
        lng: 0.0004,
    },
    GeoPoint {
        lat: 0.0014,
        lng: 0.0014,
    },
];

fn leg(points: [GeoPoint; 2], profile: MobilityProfile, mode: RouteLegMode) -> RouteRequest {
    RouteRequest::new(points[0], points[1], profile).with_legs([mode])
}

fn auto(points: [GeoPoint; 2]) -> RouteRequest {
    leg(points, ON_FOOT, RouteLegMode::Auto)
}

fn grid() -> RoutingEngine {
    let dir = tempdir().unwrap();
    let reader = persist(&large_grid_graph(), &dir.path().join("auto.mrt"));
    RoutingEngine::from_package(reader.package.clone())
}

/// The choice of a route of one automatic leg, which its segment follows.
fn choice(result: &RouteResult) -> &RouteLegChoice {
    let [choice] = result.leg_choices.as_slice() else {
        panic!("{:?}", result.leg_choices);
    };
    assert_eq!(choice.leg_index, 0);
    let mode = match result.segments[0] {
        RouteSegment::Routed(_) => RouteLegMode::Routed,
        RouteSegment::Direct(_) => RouteLegMode::Direct,
    };
    assert_eq!(choice.mode, mode);
    choice
}

/// An automatic leg is the cheaper of the routed leg with access legs and the
/// straight line at the access price, and otherwise the same leg as when the
/// request asks for that one.
#[test]
fn automatic_legs_take_the_cheaper_way() {
    let engine = grid();
    let mut points = block_points();
    points.extend(IN_BLOCK);
    let mut chosen = [0; 2];
    for profile in [ON_FOOT, MobilityProfile::Wheeled] {
        for cost_factor in [None, Some(1.0), Some(4.0)] {
            for origin in &points {
                for destination in &points {
                    if origin == destination {
                        continue;
                    }
                    let off_network = RouteOffNetworkOptions {
                        max_radius_m: Some(2_000.0),
                        cost_factor,
                        ..Default::default()
                    };
                    let factor = off_network.resolve(profile).cost_factor;
                    let route = |mode| {
                        let mut request = leg([*origin, *destination], profile, mode);
                        request.options.off_network = Some(off_network.clone());
                        engine.route(request).unwrap()
                    };
                    let routed = route(RouteLegMode::Routed);
                    let direct = route(RouteLegMode::Direct);
                    let result = route(RouteLegMode::Auto);
                    let context = format!("{profile:?} {factor} {origin:?} -> {destination:?}");
                    let choice = choice(&result);
                    let straight = routed.cost > factor * direct.duration_s;
                    chosen[usize::from(straight)] += 1;
                    assert_eq!(choice.reason, Reason::Cheaper, "{context}");
                    assert_eq!(choice.mode == RouteLegMode::Direct, straight, "{context}");
                    assert_eq!(choice.direct.cost, factor * direct.duration_s, "{context}");
                    assert_eq!(choice.routed.unwrap().cost, routed.cost, "{context}");
                    let expected = if straight { direct } else { routed };
                    assert_eq!(result.geometry, expected.geometry, "{context}");
                    assert_eq!(result.duration_s, expected.duration_s, "{context}");
                    assert_eq!(result.cost, expected.cost, "{context}");
                    assert_eq!(result.maneuvers, expected.maneuvers, "{context}");
                }
            }
        }
    }
    assert!(chosen.iter().all(|count| *count > 10), "{chosen:?}");
}

/// Access legs are on for a request with an automatic leg, so the routed way
/// counts its stretches, and the request's pace is the straight line's too.
#[test]
fn automatic_legs_count_the_ground_at_both_ends() {
    let engine = grid();
    let far = [block_points()[0], block_points()[3]];
    let routed = engine.route(auto(far)).unwrap();
    assert_eq!(choice(&routed).mode, RouteLegMode::Routed);
    assert_eq!(routed.geometry.first(), Some(&far[0]));
    assert_eq!(routed.geometry.last(), Some(&far[1]));
    assert!(
        routed.segments[0]
            .as_routed()
            .unwrap()
            .off_network
            .is_some()
    );

    let mut request = auto(IN_BLOCK);
    request.options.off_network = Some(RouteOffNetworkOptions::default().with_pace_mps(0.5));
    let slow = engine.route(request).unwrap();
    let direct = choice(&slow).direct;
    assert!((direct.duration_s - direct.distance_m / 0.5).abs() < 1e-9);
}

/// The straight line is at most two access radii long.
#[test]
fn automatic_legs_go_straight_only_within_the_radius() {
    let engine = grid();
    // The centres of two blocks that touch at a corner, 283 m apart.
    let points = [GeoPoint::new(0.0009, 0.0009), GeoPoint::new(0.0027, 0.0027)];
    let within = |radius_m| {
        let mut request = auto(points);
        request.options.off_network = Some(
            RouteOffNetworkOptions::default()
                .with_max_radius_m(radius_m)
                .with_cost_factor(1.0),
        );
        engine.route(request).unwrap()
    };
    let choices = [105.0, 145.0].map(|radius_m| {
        let choice = choice(&within(radius_m)).clone();
        (choice.mode, choice.reason)
    });
    assert_eq!(
        choices,
        [
            (RouteLegMode::Routed, Reason::DirectTooLong),
            (RouteLegMode::Direct, Reason::Cheaper)
        ]
    );
}

/// With no road in reach the leg is direct, unless it is too long: then the
/// search's error stands, with its leg.
#[test]
fn automatic_legs_go_straight_where_there_is_no_route() {
    let engine = grid();
    // About 2 km south of the grid.
    let start = GeoPoint::new(-0.018, 0.0);
    let result = engine
        .route(auto([start, GeoPoint::new(-0.018, 0.003)]))
        .unwrap();
    let near = choice(&result);
    assert_eq!(
        (near.mode, near.reason),
        (RouteLegMode::Direct, Reason::NoRoute)
    );
    assert_eq!(near.routed, None);
    let failure: RouteFailure = engine
        .route(auto([start, GeoPoint::new(-0.018, 0.012)]))
        .unwrap_err();
    assert!(failure.error.is_no_candidate(), "{failure:?}");
    assert_eq!(failure.segment_index, Some(0));
}

/// The straight line doesn't cross a motorway at ground level (FEAT-X2a).
#[test]
fn automatic_legs_do_not_go_straight_across_motorways() {
    let points = [GeoPoint::new(0.0008, 0.0), GeoPoint::new(0.0, 0.0)];
    let dir = tempdir().unwrap();
    for (bridge, expected) in [
        (false, (RouteLegMode::Routed, Reason::DirectCrossesBarrier)),
        (true, (RouteLegMode::Direct, Reason::Cheaper)),
    ] {
        let reader = persist(
            &barrier_graph(|road| road.has_bridge = bridge),
            &dir.path().join(format!("auto-barrier-{bridge}.mrt")),
        );
        let engine = RoutingEngine::from_package(reader.package.clone());
        let result = engine.route(auto(points)).unwrap();
        let choice = choice(&result);
        assert_eq!((choice.mode, choice.reason), expected, "bridge {bridge}");
    }
}

/// A closed area with no road in it still closes the straight line, while its
/// window and profiles hold, and a slow one makes it dearer.
#[test]
fn automatic_legs_heed_areas_away_from_roads() {
    let engine = grid();
    let area = |policy| {
        let corner = |lat, lng| GeoPoint::new(lat, lng);
        RouteOverlay::new(
            RouteOverlayGeometryKind::Polygon,
            vec![
                corner(0.0008, 0.0008),
                corner(0.0008, 0.0010),
                corner(0.0010, 0.0010),
                corner(0.0010, 0.0008),
            ],
            policy,
            1,
        )
    };
    let closed = || area(RouteOverlayPolicy::NoGo);
    let route = |overlay: RouteOverlay| {
        let result = engine
            .route(
                auto(IN_BLOCK)
                    .with_overlay(overlay)
                    .with_departure_at_ms(1_000),
            )
            .unwrap();
        choice(&result).clone()
    };
    let straight = (RouteLegMode::Direct, Reason::Cheaper);
    for (overlay, expected) in [
        (closed(), (RouteLegMode::Routed, Reason::DirectCrossesNoGo)),
        (closed().with_valid_to_ms(1_000), straight),
        (closed().with_profiles([MobilityProfile::Wheeled]), straight),
        (area(RouteOverlayPolicy::Warning), straight),
    ] {
        let choice = route(overlay.clone());
        assert_eq!((choice.mode, choice.reason), expected, "{overlay:?}");
    }
    let open = choice(&engine.route(auto(IN_BLOCK)).unwrap()).clone();
    let slow = route(area(RouteOverlayPolicy::SlowGo).with_cost_multiplier(5.0));
    assert_eq!(slow.direct.cost, 5.0 * open.direct.cost);
    assert_eq!(slow.direct.duration_s, open.direct.duration_s);
    assert_eq!(
        (slow.mode, slow.reason),
        (RouteLegMode::Routed, Reason::Cheaper)
    );
}

/// Legs of all three modes in one trip meet at its waypoints.
#[test]
fn automatic_legs_join_the_other_legs_of_a_trip() {
    let engine = grid();
    let far = block_points()[3];
    let request = RouteRequest::through(
        [IN_BLOCK[0], IN_BLOCK[1], far, IN_BLOCK[0], IN_BLOCK[1]],
        ON_FOOT,
    )
    .with_legs([
        RouteLegMode::Auto,
        RouteLegMode::Routed,
        RouteLegMode::Auto,
        RouteLegMode::Direct,
    ]);
    let request: RouteRequest =
        serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();
    let trip = engine.route(request).unwrap();
    let choices = trip
        .leg_choices
        .iter()
        .map(|choice| (choice.leg_index, choice.mode))
        .collect::<Vec<_>>();
    assert_eq!(
        choices,
        [(0, RouteLegMode::Direct), (2, RouteLegMode::Routed)]
    );
    assert_eq!(trip.diagnostics.waypoint_gap_count, 0);
    assert_eq!(trip.diagnostics.direct_segment_count, 2);
    for waypoint in [IN_BLOCK[1], far, IN_BLOCK[0]] {
        assert!(trip.geometry.contains(&waypoint), "{waypoint:?}");
    }
}

/// With a departure per leg, an automatic leg heeds the areas closed when it
/// leaves itself, and the times follow the way it took.
#[test]
fn automatic_legs_are_chosen_at_their_own_departure() {
    let engine = grid();
    let corner = |lat, lng| GeoPoint::new(lat, lng);
    let (open, closed) = (1_000, 100_000_000);
    let closure = RouteOverlay::new(
        RouteOverlayGeometryKind::Polygon,
        vec![
            corner(0.0008, 0.0008),
            corner(0.0008, 0.0010),
            corner(0.0010, 0.0010),
            corner(0.0010, 0.0008),
        ],
        RouteOverlayPolicy::NoGo,
        1,
    )
    .with_valid_from_ms(closed);
    let request = RouteRequest::through([IN_BLOCK[0], IN_BLOCK[1], IN_BLOCK[0]], ON_FOOT)
        .with_legs([RouteLegMode::Auto, RouteLegMode::Auto])
        .with_overlay(closure)
        .with_departure_at_ms(open);
    let choices = |request: RouteRequest| {
        let result = engine.route(request).unwrap();
        let choices = result
            .leg_choices
            .iter()
            .map(|choice| (choice.mode, choice.reason))
            .collect::<Vec<_>>();
        (result, choices)
    };
    let straight = (RouteLegMode::Direct, Reason::Cheaper);
    let around = (RouteLegMode::Routed, Reason::DirectCrossesNoGo);

    let (_, whole) = choices(request.clone());
    assert_eq!(whole, [straight, straight]);

    let (trip, waited) = choices(
        request
            .clone()
            .with_leg_departures_at_ms([None, Some(closed)]),
    );
    assert_eq!(waited, [straight, around]);
    assert_eq!(trip.leg_times[0].departure_at_ms, open);
    assert_eq!(trip.leg_times[1].departure_at_ms, closed);
    for (times, segment) in trip.leg_times.iter().zip(&trip.segments) {
        let travel_ms = times.arrival_at_ms - times.departure_at_ms;
        assert_eq!(travel_ms, (segment.duration_s() * 1000.0).ceil() as i64);
    }

    // The closure starts while the first leg is under way, on the straight
    // line: the leg after it leaves later than that.
    let direct_ms = (trip.segments[0].duration_s() * 1000.0) as i64;
    let leaving = closed - direct_ms / 2;
    let (trip, chained) = choices(request.with_leg_departures_at_ms([Some(leaving), None]));
    assert_eq!(chained, [straight, around]);
    assert_eq!(
        trip.leg_times[1].departure_at_ms,
        trip.leg_times[0].arrival_at_ms
    );
}

/// A single automatic leg gives alternatives when it is routed.
#[test]
fn routed_automatic_legs_keep_their_alternatives() {
    let engine = grid();
    let alternatives = |points| {
        let mut request = auto(points);
        request.options.alternatives.requested_alternative_count = 1;
        engine.route(request).unwrap().alternatives
    };
    assert!(matches!(
        alternatives([block_points()[0], block_points()[3]]),
        RouteAlternatives::Computed(_)
    ));
    assert_eq!(
        alternatives(IN_BLOCK),
        RouteAlternatives::UnavailableForDirectLeg
    );
}

/// A SAR `off_network` reach, costed or not, prices the straight line by its
/// time and allows twice the reach.
#[test]
fn automatic_legs_take_the_sar_reach() {
    let engine = grid();
    for costed in [false, true] {
        let mut request = leg(IN_BLOCK, MobilityProfile::Wheeled, RouteLegMode::Auto);
        let mut sar = crate::RouteSarOptions::default();
        sar.relaxations.off_network = Some(crate::sar::SarOffNetwork {
            max_leg_m: 100.0,
            costed,
        });
        request.options.sar = Some(sar);
        let result = engine.route(request.clone()).unwrap();
        let direct = choice(&result).direct;
        assert_eq!(direct.cost, direct.duration_s, "costed {costed}");
        assert_ne!(choice(&result).reason, Reason::DirectTooLong);
    }
}

/// Keeps the straight-line prices, as a pricer that knows nothing better.
struct PlainPricer;

impl crate::access::AccessPricer for PlainPricer {
    fn price(&self, query: AccessQuery<'_>) -> Vec<crate::CorrelatedLocation> {
        query.candidates
    }
}

/// A pricer prices the way to a road, not a whole leg, so the leg is routed.
#[test]
fn automatic_legs_are_routed_with_a_pricer() {
    let engine = grid();
    let mut request = auto(IN_BLOCK);
    request.options.off_network = Some(
        RouteOffNetworkOptions::default()
            .with_pricer(AccessPricerHandle(std::sync::Arc::new(PlainPricer))),
    );
    let result = engine.route(request).unwrap();
    let choice = choice(&result);
    assert_eq!(
        (choice.mode, choice.reason),
        (RouteLegMode::Routed, Reason::DirectNotPriced)
    );
}
