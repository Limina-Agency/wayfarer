use std::sync::{Arc, OnceLock};

use super::*;
use crate::reference::ReferenceEngine;
use crate::{
    LegRequest, NearestRequest, OptimizeTripRequest, RouteIsochroneContour, RouteIsochroneMetric,
    RouteIsochroneRequest, RouteMatrixRequest, RouteRequest, RoutingPackage,
};

/// Milliseconds of `2026-12-day hour:minute` on a clock, as if it were UTC
/// (the 8th is a Tuesday, the 11th a Friday, the 12th a Saturday).
fn clock_ms(day: u32, hour: u32, minute: u32) -> i64 {
    chrono::NaiveDate::from_ymd_opt(2026, 12, day)
        .unwrap()
        .and_hms_opt(hour, minute, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis()
}

fn band(days: Option<&str>, start: &str, end: &str) -> Band {
    Band::parse(&TrafficTimeBand::new(days, start, end)).unwrap()
}

#[test]
fn bands_hold_on_their_days_and_run_past_midnight_from_the_day_they_start() {
    let (monday, friday, saturday, sunday) = (0, 4, 5, 6);
    let peak = band(Some("Mo-Fr"), "07:00", "09:30");
    assert!(peak.holds(monday, 7 * 60));
    assert!(peak.holds(friday, 9 * 60 + 29));
    assert!(!peak.holds(friday, 9 * 60 + 30));
    assert!(!peak.holds(friday, 6 * 60 + 59));
    assert!(!peak.holds(saturday, 8 * 60));
    // Friday night: Saturday 01:00 is inside, Friday 01:00 is not.
    let night = band(Some("Fr"), "22:00", "02:00");
    assert!(night.holds(friday, 23 * 60));
    assert!(night.holds(saturday, 60));
    assert!(!night.holds(friday, 60));
    assert!(!night.holds(saturday, 23 * 60));
    // Sunday night runs into Monday morning (the week wraps).
    let sunday_night = band(Some("Su"), "23:00", "01:00");
    assert!(sunday_night.holds(sunday, 23 * 60 + 30));
    assert!(sunday_night.holds(monday, 30));
    // `24:00` ends the day; no days is every day; ranges wrap the week.
    let evening = band(None, "18:00", "24:00");
    assert!(evening.holds(sunday, 23 * 60 + 59));
    assert!(!evening.holds(monday, 0));
    assert_eq!(parse_days("Fr-Mo").unwrap(), 0b111_0001);
    assert_eq!(parse_days("Mo,We-Fr").unwrap(), 0b001_1101);
    assert_eq!(parse_days("sa, su").unwrap(), 0b110_0000);
    for (days, start, end) in [
        (Some("Mo-Xx"), "07:00", "09:00"),
        (Some(""), "07:00", "09:00"),
        (None, "24:00", "09:00"),
        (None, "7:0", "09:00"),
        (None, "07:00", "24:01"),
        (None, "07:00", "07:00"),
    ] {
        assert!(
            Band::parse(&TrafficTimeBand::new(days, start, end)).is_err(),
            "{days:?} {start}-{end}"
        );
    }
}

#[test]
fn local_times_give_the_weekday_and_minute() {
    assert_eq!(local_weekday_minute(clock_ms(8, 8, 15)), (1, 8 * 60 + 15));
    assert_eq!(local_weekday_minute(clock_ms(12, 0, 0)), (5, 0));
    assert_eq!(local_weekday_minute(0), (3, 0));
    assert_eq!(local_weekday_minute(-60_000), (2, 23 * 60 + 59));
}

#[test]
fn documents_are_validated() {
    let ok = TrafficSpeedRule::factor(0.5).with_road_class(RoadType::Primary);
    assert!(TrafficSpeeds::new(vec![ok.clone()]).validate().is_ok());
    let error = |rule: TrafficSpeedRule| {
        TrafficSpeeds::new(vec![ok.clone(), rule])
            .validate()
            .unwrap_err()
            .to_string()
    };
    assert!(error(TrafficSpeedRule::factor(0.5)).contains("rule 1: a rule needs a selector"));
    let both = TrafficSpeedRule {
        speed_kph: Some(30.0),
        ..ok.clone()
    };
    assert!(error(both).contains("exactly one"));
    assert!(
        error(TrafficSpeedRule::factor(11.0).with_road_class(RoadType::Primary)).contains("factor")
    );
    assert!(
        error(TrafficSpeedRule::speed(301.0).with_road_class(RoadType::Primary))
            .contains("speedKph")
    );
    let bad_band = ok
        .clone()
        .with_time_band(TrafficTimeBand::new(Some("Mo-Fr"), "07:00", "25:00"));
    assert!(error(bad_band).contains("end"));
    let bad_geometry = TrafficSpeedRule {
        geometry: Some(TrafficSpeedGeometry {
            kind: RouteOverlayGeometryKind::Polygon,
            points: vec![GeoPoint::new(43.7, 7.4), GeoPoint::new(43.8, 7.4)],
            projection_distance_m: 20,
        }),
        ..TrafficSpeedRule::speed(20.0)
    };
    assert!(error(bad_geometry).contains("geometry"));
    let wrong_format = TrafficSpeeds {
        format: Some("something-else".into()),
        ..TrafficSpeeds::new(vec![ok.clone()])
    };
    assert!(wrong_format.validate().is_err());

    // Reading a request validates the document, and unknown keys fail.
    let request: Result<RouteMatrixRequest, _> = serde_json::from_str(
        r#"{"sources": [], "targets": [], "profile": "wheeled",
            "trafficSpeeds": {"rules": [{"factor": 0.5}]}}"#,
    );
    assert!(request.unwrap_err().to_string().contains("selector"));
    let misspelled =
        TrafficSpeeds::from_json(r#"{"rules": [{"roadClass": ["primary"], "factor": 0.5}]}"#);
    assert!(matches!(misspelled, Err(TrafficSpeedsError::Json(_))));
    let parsed = TrafficSpeeds::from_json(
        r#"{"format": "wayfarer-traffic-speeds", "formatVersion": 1, "rules": [
            {"id": "peak", "roadClasses": ["primary"], "factor": 0.5,
             "times": [{"days": "Mo-Fr", "start": "07:00", "end": "09:00"}]}]}"#,
    )
    .unwrap();
    assert_eq!(parsed.rules[0].road_classes, [RoadType::Primary]);
    // The JSON form round-trips.
    let text = serde_json::to_string(&parsed).unwrap();
    assert_eq!(TrafficSpeeds::from_json(&text).unwrap(), parsed);
}

#[test]
fn the_csv_form_reads_one_rule_per_row() {
    let speeds = TrafficSpeeds::from_csv(
        "\u{feff}# weekday peaks\n\
         id,road_class,osm_way_id,direction,factor,speed_kph,days,start,end,profiles\n\
         am-peak,primary;secondary,,,0.6,,Mo-Fr,07:00,09:30,\n\
         \n\
         \"ring, inbound\",,123|456,forward,,25,,,,wheeled;truck\n\
         night,motorway,,,,90,Fr,22:00,02:00,\n",
    )
    .unwrap();
    assert_eq!(speeds.rules.len(), 3);
    let peak = &speeds.rules[0];
    assert_eq!(peak.id.as_deref(), Some("am-peak"));
    assert_eq!(peak.road_classes, [RoadType::Primary, RoadType::Secondary]);
    assert_eq!(peak.factor, Some(0.6));
    assert_eq!(
        peak.times,
        [TrafficTimeBand::new(Some("Mo-Fr"), "07:00", "09:30")]
    );
    let ring = &speeds.rules[1];
    assert_eq!(ring.id.as_deref(), Some("ring, inbound"));
    assert_eq!(ring.osm_way_ids, [123, 456]);
    assert_eq!(ring.direction, TrafficDirection::Forward);
    assert_eq!(ring.speed_kph, Some(25.0));
    assert_eq!(
        ring.profiles,
        [MobilityProfile::Wheeled, MobilityProfile::Truck]
    );
    assert!(ring.times.is_empty());
    assert_eq!(speeds.rules[2].times[0].end, "02:00");

    for (text, line, what) in [
        ("id,lanes\nx,2\n", 1, "unknown column"),
        ("road_class,factor\nfreeway,0.5\n", 2, "road class"),
        (
            "road_class,factor,start\nprimary,0.5,07:00\n",
            2,
            "start and end",
        ),
        ("road_class,factor\nprimary,fast\n", 2, "not a number"),
        ("road_class,factor\nprimary,0.5,9\n", 2, "cells"),
        ("road_class,factor\n\"primary,0.5\n", 2, "quoted"),
    ] {
        let error = TrafficSpeeds::from_csv(text).unwrap_err();
        assert!(
            matches!(&error, TrafficSpeedsError::Csv { line: at, reason } if *at == line && reason.contains(what)),
            "{text:?}: {error}"
        );
    }
    // Rows are rules, so the document's checks apply.
    assert!(matches!(
        TrafficSpeeds::from_csv("road_class,factor\nprimary,\n"),
        Err(TrafficSpeedsError::Invalid { rule: Some(0), .. })
    ));
}

/// Monaco compiled as `scripts/check.sh` does (format 3, time zone
/// `CET-1CEST`), and the road graph it was compiled from.
struct Monaco {
    package: Arc<RoutingPackage>,
    graph: Arc<wayfarer_road_graph::RoadGraph>,
}

fn monaco() -> &'static Monaco {
    static MONACO: OnceLock<Monaco> = OnceLock::new();
    MONACO.get_or_init(|| {
        let pbf =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("monaco.mrt");
        let snapshot = dir.path().join("monaco.graph");
        let mut request = wayfarer_compiler::CompileRequest::new(pbf, output.clone())
            .scratch_dir(dir.path().join("scratch"))
            .graph_id("monaco")
            .country("MC");
        request.road_graph_snapshot = Some(snapshot.clone());
        wayfarer_compiler::compile(&request, &wayfarer_compiler::CancelToken::new(), |_| {})
            .unwrap();
        Monaco {
            package: Arc::new(
                RoutingPackage::from_bytes(&std::fs::read(&output).unwrap()).unwrap(),
            ),
            graph: Arc::new(wayfarer_road_graph::load_road_graph_file(&snapshot).unwrap()),
        }
    })
}

fn engine() -> RoutingEngine {
    RoutingEngine::from_package(monaco().package.clone())
}

/// The reference oracle and an engine over one format-2 package of the road
/// graph (format 2 keeps the graph's edge ids, which the oracle reads the
/// package by). It has CCH potentials but no time zone (UTC).
fn oracle_and_engine() -> (ReferenceEngine<'static>, RoutingEngine) {
    let graph = monaco().graph.clone();
    let (bytes, _) = wayfarer_compiler::package_build::package_bytes(
        &graph,
        &wayfarer_compiler::package_build::PackageBuildOptions {
            package_format: wayfarer_package::format::PackageFormat::V2,
            ..Default::default()
        },
    )
    .unwrap();
    let package = Arc::new(RoutingPackage::from_bytes(&bytes).unwrap());
    assert!(
        package.view().cch.is_some(),
        "the oracle's package bounds with CCH potentials"
    );
    (
        ReferenceEngine::from_owned_graph(graph, package.clone()),
        RoutingEngine::from_package(package),
    )
}

const POINTS: [(f64, f64); 6] = [
    (43.7397, 7.4275),
    (43.7290, 7.4160),
    (43.7350, 7.4210),
    (43.7310, 7.4230),
    (43.7440, 7.4300),
    (43.7270, 7.4190),
];

fn point(index: usize) -> GeoPoint {
    GeoPoint::new(POINTS[index].0, POINTS[index].1)
}

/// Every main road (motorway to tertiary) at `factor` of its speed.
fn main_roads(factor: f64) -> TrafficSpeedRule {
    TrafficSpeedRule {
        road_classes: vec![
            RoadType::Motorway,
            RoadType::Primary,
            RoadType::Secondary,
            RoadType::Tertiary,
        ],
        ..TrafficSpeedRule::factor(factor)
    }
}

/// Weekday mornings, 07:00 to 09:30, on the main roads at a third of their
/// speed.
fn rush_hour() -> TrafficSpeeds {
    TrafficSpeeds::new(vec![
        main_roads(1.0 / 3.0).with_time_band(TrafficTimeBand::new(Some("Mo-Fr"), "07:00", "09:30")),
    ])
}

fn route_duration(engine: &RoutingEngine, request: RouteRequest) -> f64 {
    engine.route(request).unwrap().duration_s
}

#[test]
fn a_rush_hour_rule_slows_a_route_only_inside_its_band() {
    let engine = engine();
    let zone = engine
        .time_zone()
        .expect("Monaco is compiled with its time zone");
    assert_eq!(zone.utc_offset_s(clock_ms(8, 7, 0)), 3_600);
    let bound = Arc::new(engine.bind_traffic_speeds(rush_hour()).unwrap());
    assert!(bound.report().is_complete(), "{:?}", bound.report());
    assert!(bound.report().edge_count > 0);
    let plain = RouteRequest::through([point(0), point(2), point(1)], MobilityProfile::Wheeled);
    let at = |local_ms: i64| {
        plain
            .clone()
            .with_traffic_speeds(bound.clone())
            .tap(|request| request.departure_at_ms = Some(engine.utc_ms_from_local_ms(local_ms)))
    };
    let free = route_duration(
        &engine,
        RouteRequest {
            departure_at_ms: Some(engine.utc_ms_from_local_ms(clock_ms(8, 8, 0))),
            ..plain.clone()
        },
    );
    // Tuesday 08:00 local is 07:00 UTC: inside the band.
    let peak = route_duration(&engine, at(clock_ms(8, 8, 0)));
    assert!(peak > free * 1.2, "peak {peak} s, free {free} s");
    // 09:30 local ends it; 06:59 is before it; Saturday is off; and 07:30
    // UTC (08:30 local) is inside while 08:45 UTC (09:45 local) is not, so
    // the band is read in local time.
    for local in [clock_ms(8, 9, 30), clock_ms(8, 6, 59), clock_ms(12, 8, 0)] {
        assert_eq!(route_duration(&engine, at(local)), free);
    }
    let utc = |utc_ms: i64| {
        plain
            .clone()
            .with_traffic_speeds(bound.clone())
            .tap(|request| request.departure_at_ms = Some(utc_ms))
    };
    assert_eq!(route_duration(&engine, utc(clock_ms(8, 7, 30))), peak);
    assert_eq!(route_duration(&engine, utc(clock_ms(8, 8, 45))), free);
    // The inline document gives what the bound one does.
    assert_eq!(
        route_duration(
            &engine,
            plain
                .clone()
                .with_traffic_speeds(rush_hour())
                .tap(|request| request.departure_at_ms = Some(clock_ms(8, 7, 0)))
        ),
        peak
    );
    // A banded document needs a time.
    let error = engine
        .route(plain.clone().with_traffic_speeds(bound.clone()))
        .unwrap_err()
        .error;
    assert!(
        matches!(error, RouteError::InvalidRequest { reason } if reason.contains("departureAtMs"))
    );
    // Walkers are not slowed by default.
    let walk = RouteRequest::through([point(0), point(1)], MobilityProfile::OnFoot);
    assert_eq!(
        route_duration(
            &engine,
            walk.clone()
                .with_traffic_speeds(bound.clone())
                .tap(|request| request.departure_at_ms = Some(clock_ms(8, 7, 0)))
        ),
        route_duration(&engine, walk)
    );
    // The active rules, as the CLI reports them.
    assert_eq!(
        bound.active_rules(Some(clock_ms(8, 7, 0)), MobilityProfile::Wheeled),
        [0]
    );
    assert!(
        bound
            .active_rules(Some(clock_ms(8, 7, 0)), MobilityProfile::OnFoot)
            .is_empty()
    );
}

#[test]
fn each_leg_meets_the_band_it_leaves_in() {
    let engine = engine();
    let bound = Arc::new(engine.bind_traffic_speeds(rush_hour()).unwrap());
    // Tuesday 09:29 and 11:00 local.
    let (peak, off_peak) = (clock_ms(8, 8, 29), clock_ms(8, 10, 0));
    let request = RouteRequest::through([point(0), point(2), point(1)], MobilityProfile::Wheeled);
    let legs = |request: &RouteRequest| {
        let route = engine.route(request.clone()).unwrap();
        route
            .segments
            .iter()
            .map(|segment| segment.duration_s())
            .collect::<Vec<_>>()
    };
    let free = legs(&request);
    // An inline document is bound once for the request.
    let request = request.with_traffic_speeds(rush_hour());
    let slow = legs(&request.clone().with_departure_at_ms(peak));
    assert!(slow[0] > free[0] && slow[1] > free[1], "{slow:?} {free:?}");
    let mixed = legs(
        &request
            .clone()
            .with_leg_departures_at_ms([Some(peak), Some(off_peak)]),
    );
    assert_eq!(mixed, [slow[0], free[1]]);

    // The bands follow the request's own offset: 10:00 UTC is 08:00 at UTC-2.
    let mut elsewhere = request.with_departure_at_ms(off_peak);
    assert_eq!(legs(&elsewhere), free);
    elsewhere.options.utc_offset_s = Some(-7_200);
    assert_eq!(legs(&elsewhere), slow);
    assert_eq!(
        bound.active_rules_in(Some(off_peak), Some(-7_200), MobilityProfile::Wheeled),
        [0]
    );
    assert!(
        bound
            .active_rules_in(Some(off_peak), None, MobilityProfile::Wheeled)
            .is_empty()
    );
}

trait Tap: Sized {
    fn tap(mut self, change: impl FnOnce(&mut Self)) -> Self {
        change(&mut self);
        self
    }
}

impl<T> Tap for T {}

#[test]
fn matrices_isochrones_nearest_and_trips_reflect_the_band() {
    let engine = engine();
    let bound = Arc::new(engine.bind_traffic_speeds(rush_hour()).unwrap());
    let (peak, off_peak) = (clock_ms(8, 7, 0), clock_ms(8, 11, 0));
    let points = (0..POINTS.len()).map(point).collect::<Vec<_>>();
    let matrix = |at: Option<i64>, traffic: bool| {
        let mut request =
            RouteMatrixRequest::new(points.clone(), points.clone(), MobilityProfile::Wheeled);
        request.departure_at_ms = at;
        if traffic {
            request = request.with_traffic_speeds(bound.clone());
        }
        engine.matrix(request)
    };
    let free = matrix(None, false);
    let slow = matrix(Some(peak), true);
    assert_eq!(matrix(Some(off_peak), true), free);
    let mut slower = 0;
    for (free, slow) in free.cells.iter().zip(&slow.cells) {
        let (Some(free), Some(slow)) = (free.duration_s, slow.duration_s) else {
            continue;
        };
        assert!(slow >= free - 1e-6, "{slow} < {free}");
        slower += usize::from(slow > free * 1.05);
    }
    assert!(slower > 10, "{slower} cells slower");

    let isochrone = |at: i64| {
        let mut request = RouteIsochroneRequest::new(
            point(0),
            MobilityProfile::Wheeled,
            vec![RouteIsochroneContour {
                contour: 120.0,
                metric: RouteIsochroneMetric::TimeSeconds,
            }],
        )
        .with_traffic_speeds(bound.clone());
        request.departure_at_ms = Some(at);
        engine.isochrone(request).unwrap().buckets[0].edge_ids.len()
    };
    let (reach_peak, reach_off_peak) = (isochrone(peak), isochrone(off_peak));
    assert!(
        reach_peak * 10 < reach_off_peak * 9,
        "{reach_peak} vs {reach_off_peak}"
    );

    let nearest = |at: i64| {
        let mut request =
            NearestRequest::new(point(0), points[1..].to_vec(), 2, MobilityProfile::Wheeled)
                .with_traffic_speeds(bound.clone());
        request.departure_at_ms = Some(at);
        engine.nearest(request).unwrap().hits[0].duration_s
    };
    assert!(nearest(peak) > nearest(off_peak));

    let trip = |at: i64| {
        let mut request = OptimizeTripRequest::new(points[..4].to_vec(), MobilityProfile::Wheeled)
            .with_traffic_speeds(bound.clone());
        request.departure_at_ms = Some(at);
        let result = engine.optimize_trip(request.clone()).unwrap();
        // The trip's route request keeps the traffic speeds.
        assert!(request.route_request(&result).traffic_speeds.is_some());
        result.duration_s
    };
    assert!(trip(peak) > trip(off_peak));
}

#[test]
fn a_band_past_midnight_holds_on_the_morning_after_its_day() {
    let engine = engine();
    let friday_night =
        TrafficSpeeds::new(vec![main_roads(0.25).with_time_band(TrafficTimeBand::new(
            Some("Fr"),
            "22:00",
            "02:00",
        ))]);
    let bound = Arc::new(engine.bind_traffic_speeds(friday_night).unwrap());
    let duration = |local_ms: i64| {
        let mut request = RouteRequest::new(point(0), point(1), MobilityProfile::Wheeled)
            .with_traffic_speeds(bound.clone());
        request.departure_at_ms = Some(engine.utc_ms_from_local_ms(local_ms));
        route_duration(&engine, request)
    };
    let free = duration(clock_ms(11, 12, 0));
    assert!(duration(clock_ms(11, 23, 0)) > free * 1.5);
    assert!(duration(clock_ms(12, 1, 0)) > free * 1.5);
    assert_eq!(duration(clock_ms(11, 1, 0)), free);
    assert_eq!(duration(clock_ms(12, 2, 0)), free);
}

#[test]
fn binding_reports_unresolved_selectors() {
    let engine = engine();
    let package = engine.package();
    let some_edge = package.view().edge_id(0);
    let way = {
        let graph = package.view();
        (0..graph.edge_count)
            .map(|edge| graph.si_way.get(graph.edge_shared_info[edge] as usize))
            .find(|way| *way != 0)
            .unwrap()
    };
    let document = TrafficSpeeds {
        rules: vec![
            TrafficSpeedRule {
                id: Some("edges".into()),
                edge_ids: vec![some_edge, u64::MAX - 7],
                ..TrafficSpeedRule::speed(20.0)
            },
            TrafficSpeedRule {
                id: Some("ways".into()),
                osm_way_ids: vec![way, 1],
                ..TrafficSpeedRule::speed(20.0)
            },
            TrafficSpeedRule {
                id: Some("forward".into()),
                osm_way_ids: vec![way],
                direction: TrafficDirection::Forward,
                ..TrafficSpeedRule::speed(20.0)
            },
            TrafficSpeedRule {
                id: Some("far away".into()),
                geometry: Some(TrafficSpeedGeometry {
                    kind: RouteOverlayGeometryKind::Polygon,
                    points: vec![
                        GeoPoint::new(50.0, 19.0),
                        GeoPoint::new(50.0, 19.1),
                        GeoPoint::new(50.1, 19.1),
                    ],
                    projection_distance_m: 20,
                }),
                ..TrafficSpeedRule::speed(20.0)
            },
            TrafficSpeedRule {
                id: Some("trunk".into()),
                highways: vec!["primary".into()],
                ..TrafficSpeedRule::factor(0.5)
            },
        ],
        ..TrafficSpeeds::default()
    };
    let bound = engine.bind_traffic_speeds(document.clone()).unwrap();
    let report = bound.report();
    assert!(!report.is_complete());
    assert_eq!(report.rules[0].edge_count, 1);
    assert_eq!(report.rules[0].unresolved_edge_ids, [u64::MAX - 7]);
    assert!(report.rules[1].edge_count >= 1);
    assert_eq!(report.rules[1].unresolved_osm_way_ids, [1]);
    assert!(report.rules[1].unresolved_edge_ids.is_empty());
    assert!(report.rules[2].edge_count >= 1);
    assert!(
        report.rules[2].edge_count < report.rules[1].edge_count || report.rules[1].edge_count == 1
    );
    assert_eq!(report.rules[3].edge_count, 0);
    assert!(!report.rules[3].is_complete());
    assert!(
        report.rules[4].edge_count > 0,
        "Monaco has highway=primary roads"
    );
    // The report names rules in JSON as the CLI prints it.
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(
        json["rules"][1]["unresolvedOsmWayIds"],
        serde_json::json!([1])
    );

    // Edge ids hold only on the package the document names.
    let elsewhere = engine
        .bind_traffic_speeds(TrafficSpeeds {
            dataset_hash: Some("0".repeat(64)),
            ..document.clone()
        })
        .unwrap();
    assert!(elsewhere.report().rules[0].dataset_mismatch);
    assert_eq!(elsewhere.report().rules[0].edge_count, 0);
    let here = engine
        .bind_traffic_speeds(TrafficSpeeds {
            dataset_hash: Some(package.dataset_hash().to_string()),
            ..document
        })
        .unwrap();
    assert_eq!(here.report().rules[0].edge_count, 1);

    // A bound document is refused on another package.
    let (_, other) = oracle_and_engine();
    let error = other
        .route(
            RouteRequest::new(point(0), point(1), MobilityProfile::Wheeled)
                .with_traffic_speeds(bound),
        )
        .unwrap_err()
        .error;
    assert!(
        matches!(error, RouteError::InvalidRequest { reason } if reason.contains("another package"))
    );
}

/// The request's options with the traffic speeds at `at` applied, as the
/// engine applies them (for the oracle, which reads options only).
fn resolved(
    engine: &RoutingEngine,
    speeds: &TrafficSpeedsRef,
    profile: MobilityProfile,
    at: i64,
) -> RouteOptions {
    let mut options = RouteOptions::default();
    crate::time::resolve_evaluation_time(engine, Some(at), &mut options);
    apply_traffic_speeds(engine, Some(speeds), profile, &mut options).unwrap();
    options
}

fn assert_close(expected: f64, actual: f64, what: &str) {
    assert!(
        (expected - actual).abs() <= 1e-4 * expected.max(1.0),
        "{what}: reference {expected} vs engine {actual}"
    );
}

/// Faster-than-free-flow and slower speeds stay exact against the
/// reference oracle (plain Dijkstra over the road graph's own records), on
/// routes and matrices, with discount gates and with the scaled fallback.
#[test]
fn traffic_speeds_match_the_reference_oracle() {
    let (oracle, engine) = oracle_and_engine();
    let at = clock_ms(8, 8, 0);
    for (label, document) in [
        (
            "faster main roads",
            TrafficSpeeds::new(vec![main_roads(1.8)]),
        ),
        (
            "slower main roads",
            TrafficSpeeds::new(vec![main_roads(0.4)]),
        ),
        (
            "mixed, last rule wins",
            TrafficSpeeds::new(vec![
                main_roads(0.5),
                TrafficSpeedRule {
                    road_classes: vec![RoadType::Residential],
                    ..TrafficSpeedRule::speed(90.0)
                },
                TrafficSpeedRule {
                    road_classes: vec![RoadType::Secondary],
                    ..TrafficSpeedRule::factor(2.5)
                },
            ]),
        ),
    ] {
        let speeds = TrafficSpeedsRef::from(engine.bind_traffic_speeds(document).unwrap());
        for gate_limit in [None, Some(0)] {
            crate::package::search::gates::force_gate_limit(gate_limit);
            for profile in [MobilityProfile::Wheeled, MobilityProfile::Truck] {
                if !engine.package().supports_profile(profile) {
                    continue;
                }
                let options = resolved(&engine, &speeds, profile, at);
                assert!(!options.edge_speed_overrides.is_empty(), "{label}");
                for (from, to) in [(0, 1), (1, 0), (4, 5), (2, 3), (5, 4)] {
                    let mut leg = LegRequest::new(point(from), point(to), profile);
                    leg.options = options.clone();
                    let expected = oracle.route_leg(leg.clone()).unwrap();
                    let actual = engine.route_leg(leg).unwrap();
                    let what = format!("{label}, {profile:?}, {from}->{to}, gates {gate_limit:?}");
                    assert_close(expected.cost, actual.cost, &what);
                    assert_close(expected.duration_s, actual.duration_s, &what);
                    // The request field gives the leg the resolved options do.
                    let mut request = RouteRequest::new(point(from), point(to), profile)
                        .with_traffic_speeds(speeds.clone());
                    request.departure_at_ms = Some(at);
                    let routed = engine.route(request).unwrap();
                    assert_eq!(routed.edge_ids, actual.edge_ids, "{what}");
                    assert_close(actual.cost, routed.cost, &what);
                }
                let points = (0..POINTS.len()).map(point).collect::<Vec<_>>();
                let mut matrix = RouteMatrixRequest::new(points.clone(), points.clone(), profile);
                matrix.options = options.clone();
                let expected = oracle.matrix(matrix.clone());
                let mut request = RouteMatrixRequest::new(points.clone(), points, profile)
                    .with_traffic_speeds(speeds.clone());
                request.departure_at_ms = Some(at);
                let actual = engine.matrix(request);
                for (expected, actual) in expected.cells.iter().zip(&actual.cells) {
                    let what = format!(
                        "{label}, {profile:?}, cell {}->{}, gates {gate_limit:?}",
                        expected.source_index, expected.target_index
                    );
                    assert_eq!(expected.status, actual.status, "{what}");
                    if let (Some(expected), Some(actual)) = (expected.cost, actual.cost) {
                        assert_close(expected, actual, &what);
                    }
                }
            }
        }
        crate::package::search::gates::force_gate_limit(None);
    }
}

/// Isochrones with faster speeds reach what the oracle reaches.
#[test]
fn faster_speeds_keep_isochrones_exact() {
    let (oracle, engine) = oracle_and_engine();
    let speeds = TrafficSpeedsRef::from(
        engine
            .bind_traffic_speeds(TrafficSpeeds::new(vec![main_roads(1.6)]))
            .unwrap(),
    );
    let options = resolved(
        &engine,
        &speeds,
        MobilityProfile::Wheeled,
        clock_ms(8, 8, 0),
    );
    let mut request = RouteIsochroneRequest::new(
        point(0),
        MobilityProfile::Wheeled,
        vec![RouteIsochroneContour {
            contour: 150.0,
            metric: RouteIsochroneMetric::TimeSeconds,
        }],
    );
    request.options = options;
    let expected = oracle.isochrone(request.clone()).unwrap();
    let actual = engine.isochrone(request).unwrap();
    let edges = |result: &crate::RouteIsochroneResult| {
        let mut edges = result.buckets[0].edge_ids.clone();
        edges.sort_unstable();
        edges
    };
    assert_eq!(edges(&expected), edges(&actual));
}
