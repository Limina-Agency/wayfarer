//! The server on a Monaco package compiled from the fixture, over real
//! sockets with a small std-only HTTP client: every endpoint of the own API
//! and the OSRM subset, errors, limits, timeouts and shutdown.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};
use wayfarer::{GeoPoint, MobilityProfile, RouteRequest, RoutingEngine};
use wayfarer_server::http::Limits;
use wayfarer_server::osrm::geometry::decode_polyline;
use wayfarer_server::{App, Package, RunningServer, Server, ServerConfig, Settings};

/// Avenue des Spélugues, Boulevard Albert 1er and Avenue Albert II, as
/// `lng,lat`.
const A: &str = "7.4275,43.7397";
const B: &str = "7.4210,43.7350";
const C: &str = "7.4160,43.7290";
/// Open sea south of Monaco-Ville: no road within reach.
const SEA: &str = "7.4300,43.7200";

/// The Monaco package, compiled once per test run.
fn package_path() -> &'static PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("wayfarer-server-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let output = dir.join("monaco.mrt");
        let pbf = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let request = wayfarer_compiler::CompileRequest::new(pbf, &output)
            .country("MC")
            .graph_id("monaco");
        wayfarer_compiler::compile(&request, &wayfarer_compiler::CancelToken::new(), |_| {})
            .expect("compile the Monaco fixture");
        output
    })
}

fn start(settings: Settings, limits: Limits) -> RunningServer {
    let path = package_path();
    let packages = vec![
        Package::open("monaco", path).unwrap(),
        Package::open("mc2", path).unwrap(),
    ];
    let app = App::new(packages, settings).unwrap();
    let config = ServerConfig {
        bind: SocketAddr::from(([127, 0, 0, 1], 0)),
        threads: 4,
        limits,
    };
    Server::bind(app, config).unwrap().spawn().unwrap()
}

/// The server most tests share, with CORS on.
fn server() -> SocketAddr {
    static SERVER: OnceLock<RunningServer> = OnceLock::new();
    SERVER
        .get_or_init(|| {
            start(
                Settings {
                    cors_origin: Some("*".into()),
                    ..Settings::default()
                },
                Limits {
                    max_body_bytes: 64 * 1024,
                    ..Limits::default()
                },
            )
        })
        .local_addr()
}

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&self.body)))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}

/// Sends `raw` and reads the whole response (the server closes the
/// connection after it).
fn send_raw(address: SocketAddr, raw: &[u8]) -> Reply {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    stream.write_all(raw).unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a response head");
    let head = String::from_utf8(response[..split].to_vec()).unwrap();
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .expect("a status");
    Reply {
        status,
        head,
        body: response[split + 4..].to_vec(),
    }
}

fn send(address: SocketAddr, method: &str, target: &str, body: &str) -> Reply {
    let raw = format!(
        "{method} {target} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    send_raw(address, raw.as_bytes())
}

fn get(target: &str) -> Reply {
    send(server(), "GET", target, "")
}

fn post(target: &str, body: Value) -> Reply {
    send(server(), "POST", target, &body.to_string())
}

fn point(text: &str) -> Value {
    let (lng, lat) = text.split_once(',').unwrap();
    json!({"lat": lat.parse::<f64>().unwrap(), "lng": lng.parse::<f64>().unwrap()})
}

fn geo(text: &str) -> GeoPoint {
    let (lng, lat) = text.split_once(',').unwrap();
    GeoPoint::new(lat.parse().unwrap(), lng.parse().unwrap())
}

#[test]
fn health_info_and_package_prefixes() {
    let reply = get("/health");
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.json(),
        json!({"status": "ok", "packages": ["monaco", "mc2"]})
    );
    assert_eq!(reply.header("access-control-allow-origin"), Some("*"));
    assert_eq!(reply.header("content-type"), Some("application/json"));

    let info = get("/v1/info").json();
    assert_eq!(info["name"], "monaco");
    assert_eq!(info["package"]["graphId"], "monaco");
    assert_eq!(info["package"]["countryCode"], "MC");
    assert!(info["package"]["edgeCount"].as_u64().unwrap() > 1000);
    assert_eq!(get("/mc2/v1/info").json()["name"], "mc2");
    assert_eq!(get("/mc2/health").status, 200);
    assert_eq!(get("/").json()["service"], "wayfarer-server");

    let missing = get("/nowhere");
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json()["code"], "not_found");
    let head = send(server(), "HEAD", "/health", "");
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert!(
        head.header("content-length")
            .unwrap()
            .parse::<usize>()
            .unwrap()
            > 0
    );
}

#[test]
fn own_api_answers_every_operation() {
    let route = post(
        "/v1/route",
        json!({"locations": [{"point": point(A)}, {"point": point(C)}], "profile": "wheeled"}),
    );
    assert_eq!(route.status, 200);
    let route = route.json();
    // The same route the engine computes in process.
    let engine = RoutingEngine::open(package_path()).unwrap();
    let expected = engine
        .route(RouteRequest::through(
            [geo(A), geo(C)],
            MobilityProfile::Wheeled,
        ))
        .unwrap();
    assert_eq!(route["distanceM"].as_f64().unwrap(), expected.distance_m);
    assert_eq!(route["sourceId"], "monaco");
    assert!(route["maneuvers"].as_array().unwrap().len() > 2);

    let matrix = post(
        "/v1/matrix",
        json!({"sources": [point(A)], "targets": [point(B), point(C)], "profile": "wheeled"}),
    )
    .json();
    assert_eq!(matrix["cells"].as_array().unwrap().len(), 2);

    let nearest = post(
        "/v1/nearest",
        json!({"source": point(A), "targets": [point(B), point(C)], "k": 1, "profile": "wheeled"}),
    )
    .json();
    assert_eq!(nearest["hits"][0]["targetIndex"], 0);

    let trip = post(
        "/v1/trip",
        json!({"stops": [point(A), point(C), point(B)], "profile": "wheeled"}),
    )
    .json();
    assert_eq!(trip["order"].as_array().unwrap().len(), 3);
    assert_eq!(trip["order"][0], 0);

    let isochrone = post(
        "/v1/isochrone",
        json!({
            "origin": point(A),
            "profile": "on_foot",
            "contours": [{"contour": 300, "metric": "time_seconds"}],
        }),
    );
    assert_eq!(
        isochrone.status,
        200,
        "{}",
        String::from_utf8_lossy(&isochrone.body)
    );

    let samples: Vec<Value> = [A, B]
        .iter()
        .enumerate()
        .map(|(index, at)| json!({"position": point(at), "sampledAtMs": index as i64 * 60_000}))
        .collect();
    let matched = post(
        "/v1/match",
        json!({"samples": samples, "profile": "wheeled"}),
    );
    assert_eq!(
        matched.status,
        200,
        "{}",
        String::from_utf8_lossy(&matched.body)
    );
    assert!(matched.json()["matchedSampleCount"].as_u64().unwrap() >= 1);

    let snap = post("/v1/snap", json!({"point": point(A), "profile": "on_foot"})).json();
    assert!(!snap["candidates"].as_array().unwrap().is_empty());

    // The second package answers through its prefix.
    let snap = post(
        "/mc2/v1/snap",
        json!({"point": point(A), "profile": "on_foot"}),
    );
    assert_eq!(snap.status, 200);
}

#[test]
fn own_api_errors_carry_engine_codes() {
    let bad = send(server(), "POST", "/v1/route", "{not json");
    assert_eq!(bad.status, 400);
    assert_eq!(bad.json()["code"], "invalid_argument");

    let sea = post(
        "/v1/route",
        json!({"locations": [{"point": point(A)}, {"point": point(SEA)}], "profile": "wheeled"}),
    );
    assert_eq!(sea.status, 422);
    let sea = sea.json();
    assert_eq!(sea["code"], "no_candidate");
    assert_eq!(sea["segmentIndex"], 0);
    assert!(sea["diagnostics"].is_object());

    let too_far = post(
        "/v1/snap",
        json!({"point": point(A), "profile": "wheeled", "maxDistanceM": 20_000}),
    );
    assert_eq!(too_far.status, 400);
    assert_eq!(too_far.json()["code"], "request_too_large");

    let stops: Vec<Value> = (0..13)
        .map(|index| json!({"lat": 43.73 + index as f64 * 0.0005, "lng": 7.42}))
        .collect();
    let trip = post("/v1/trip", json!({"stops": stops, "profile": "wheeled"}));
    assert_eq!(trip.status, 400);
    assert_eq!(trip.json()["code"], "request_too_large");

    let wrong_method = get("/v1/route");
    assert_eq!(wrong_method.status, 405);
    assert_eq!(wrong_method.header("allow"), Some("POST"));
}

fn osrm(target: &str) -> Value {
    let reply = get(target);
    let body = reply.json();
    assert_eq!(reply.status, 200, "{target}: {body}");
    assert_eq!(body["code"], "Ok", "{target}: {body}");
    body
}

#[test]
fn osrm_route_has_legs_steps_and_waypoints() {
    let body = osrm(&format!(
        "/route/v1/driving/{A};{B};{C}?steps=true&overview=full&annotations=distance,duration"
    ));
    let route = &body["routes"][0];
    let legs = route["legs"].as_array().unwrap();
    assert_eq!(legs.len(), 2);
    assert_eq!(route["weight_name"], "cost");
    let leg_sum: f64 = legs
        .iter()
        .map(|leg| leg["distance"].as_f64().unwrap())
        .sum();
    assert!((leg_sum - route["distance"].as_f64().unwrap()).abs() < 0.2);
    for leg in legs {
        let steps = leg["steps"].as_array().unwrap();
        assert_eq!(steps.first().unwrap()["maneuver"]["type"], "depart");
        assert_eq!(steps.last().unwrap()["maneuver"]["type"], "arrive");
        assert!(steps.len() > 2);
        for step in steps {
            let maneuver = &step["maneuver"];
            assert_eq!(maneuver["location"].as_array().unwrap().len(), 2);
            assert!(maneuver["bearing_after"].as_u64().unwrap() < 360);
            assert!(maneuver["bearing_before"].as_u64().unwrap() < 360);
            assert!(!step["intersections"].as_array().unwrap().is_empty());
            assert_eq!(step["mode"], "driving");
            // Step geometry is a precision-5 polyline by default.
            assert!(decode_polyline(step["geometry"].as_str().unwrap(), 5).is_some());
        }
        let annotation = &leg["annotation"];
        assert_eq!(
            annotation["distance"].as_array().unwrap().len(),
            annotation["duration"].as_array().unwrap().len()
        );
        assert!(!leg["summary"].as_str().unwrap().is_empty());
    }
    // The overview starts where the first waypoint snapped.
    let geometry = decode_polyline(route["geometry"].as_str().unwrap(), 5).unwrap();
    let waypoints = body["waypoints"].as_array().unwrap();
    assert_eq!(waypoints.len(), 3);
    let first = &waypoints[0]["location"];
    let snapped = GeoPoint::new(first[1].as_f64().unwrap(), first[0].as_f64().unwrap());
    assert!(geometry[0].distance_to(snapped) < 2.0);
    assert_eq!(waypoints[0]["name"], "Avenue des Spélugues");
    assert_eq!(waypoints[0]["hint"], "");
    assert!(waypoints[0]["distance"].as_f64().unwrap() < 75.0);

    // Without steps, a leg's steps are empty; without an overview there is
    // no geometry.
    let body = osrm(&format!("/route/v1/car/{A};{C}?overview=false"));
    assert!(body["routes"][0].get("geometry").is_none());
    assert_eq!(body["routes"][0]["legs"][0]["steps"], json!([]));

    // Other formats, alternatives and a Wayfarer profile name.
    let body = osrm(&format!(
        "/route/v1/driving/{A};{C}.json?geometries=geojson&alternatives=2"
    ));
    assert_eq!(body["routes"][0]["geometry"]["type"], "LineString");
    assert!(body["routes"].as_array().unwrap().len() >= 2);
    let body = osrm(&format!(
        "/route/v1/on_foot/{A};{C}?geometries=polyline6&steps=true"
    ));
    let six = body["routes"][0]["geometry"].as_str().unwrap();
    assert!(decode_polyline(six, 6).unwrap().len() > 2);
    assert_eq!(body["routes"][0]["legs"][0]["steps"][0]["mode"], "walking");
    let body = osrm(&format!(
        "/mc2/route/v1/driving/polyline({})?skip_waypoints=true",
        wayfarer_server::osrm::geometry::encode_polyline(&[geo(A), geo(C)], 5)
    ));
    assert!(body.get("waypoints").is_none());

    let reply = get(&format!(
        "/route/v1/driving/{A};{C}?continue_straight=false&hints=;&generate_hints=false"
    ));
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.header("x-wayfarer-ignored"),
        Some("continue_straight")
    );
}

#[test]
fn osrm_table_nearest_trip_and_match() {
    let table = osrm(&format!(
        "/table/v1/driving/{A};{B};{C}?annotations=duration,distance&sources=0;2"
    ));
    let durations = table["durations"].as_array().unwrap();
    assert_eq!(durations.len(), 2);
    assert_eq!(durations[0].as_array().unwrap().len(), 3);
    assert_eq!(durations[0][0], 0.0);
    assert_eq!(durations[1][2], 0.0);
    assert!(durations[0][2].as_f64().unwrap() > 60.0);
    assert!(table["distances"][0][2].as_f64().unwrap() > 1000.0);
    assert_eq!(table["sources"].as_array().unwrap().len(), 2);
    assert_eq!(table["destinations"].as_array().unwrap().len(), 3);
    let table = osrm(&format!("/table/v1/driving/{A};{C}?scale_factor=2"));
    assert!(table.get("distances").is_none());
    let scaled = table["durations"][0][1].as_f64().unwrap();
    let plain = osrm(&format!("/table/v1/driving/{A};{C}"))["durations"][0][1]
        .as_f64()
        .unwrap();
    assert!((scaled - 2.0 * plain).abs() < 0.2);

    // A coordinate off the roads gets null cells, or the fallback speed's.
    let table = osrm(&format!("/table/v1/driving/{A};{SEA}?api_key=ignored"));
    assert_eq!(table["durations"][0][1], Value::Null);
    assert_eq!(table["destinations"][1]["location"], json!([7.43, 43.72]));
    let table = osrm(&format!("/table/v1/driving/{A};{SEA}?fallback_speed=10"));
    assert!(table["durations"][0][1].as_f64().unwrap() > 0.0);
    assert_eq!(
        table["fallback_speed_cells"],
        json!([[0, 1], [1, 0], [1, 1]])
    );
    assert_eq!(table["durations"][1][1], 0.0);

    let nearest = osrm(&format!("/nearest/v1/foot/{A}?number=2"));
    let waypoints = nearest["waypoints"].as_array().unwrap();
    assert!(!waypoints.is_empty() && waypoints.len() <= 2);
    assert!(
        waypoints[0]["distance"].as_f64().unwrap()
            <= waypoints.last().unwrap()["distance"].as_f64().unwrap()
    );

    let trip = osrm(&format!("/trip/v1/driving/{A};{C};{B}?steps=true"));
    let trips = trip["trips"].as_array().unwrap();
    assert_eq!(trips.len(), 1);
    assert_eq!(trips[0]["legs"].as_array().unwrap().len(), 3);
    let mut order: Vec<u64> = trip["waypoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|waypoint| {
            assert_eq!(waypoint["trips_index"], 0);
            waypoint["waypoint_index"].as_u64().unwrap()
        })
        .collect();
    assert_eq!(order[0], 0);
    order.sort_unstable();
    assert_eq!(order, [0, 1, 2]);
    let one_way = osrm(&format!(
        "/trip/v1/driving/{A};{C};{B}?roundtrip=false&source=first&destination=last"
    ));
    assert_eq!(one_way["trips"][0]["legs"].as_array().unwrap().len(), 2);
    assert_eq!(one_way["waypoints"][0]["waypoint_index"], 0);
    assert_eq!(one_way["waypoints"][2]["waypoint_index"], 2);

    // A trace along a route, a little off the road, a sample every 20 s.
    let route = osrm(&format!(
        "/route/v1/driving/{B};{C}?overview=full&geometries=geojson"
    ));
    let line = route["routes"][0]["geometry"]["coordinates"]
        .as_array()
        .unwrap()
        .clone();
    let trace: Vec<String> = line
        .iter()
        .step_by((line.len() / 6).max(1))
        .map(|at| {
            format!(
                "{:.6},{:.6}",
                at[0].as_f64().unwrap() + 0.00002,
                at[1].as_f64().unwrap() + 0.00002
            )
        })
        .collect();
    assert!(trace.len() >= 4);
    let timestamps: Vec<String> = (0..trace.len())
        .map(|index| (1_700_000_000 + index * 20).to_string())
        .collect();
    let matched = osrm(&format!(
        "/match/v1/driving/{}?timestamps={}&radiuses={}&steps=true&geometries=geojson",
        trace.join(";"),
        timestamps.join(";"),
        vec!["15"; trace.len()].join(";"),
    ));
    let tracepoints = matched["tracepoints"].as_array().unwrap();
    assert_eq!(tracepoints.len(), trace.len());
    let matchings = matched["matchings"].as_array().unwrap();
    assert!(!matchings.is_empty());
    let confidence = matchings[0]["confidence"].as_f64().unwrap();
    assert!((0.0..=1.0).contains(&confidence));
    // Every sample matches, in one matching with a leg between each pair.
    assert!(tracepoints.iter().all(|point| !point.is_null()));
    assert_eq!(matchings.len(), 1);
    let legs = matchings[0]["legs"].as_array().unwrap();
    assert_eq!(legs.len(), trace.len() - 1);
    assert_eq!(legs[0]["steps"][0]["maneuver"]["type"], "depart");
    for point in tracepoints.iter().filter(|point| !point.is_null()) {
        assert_eq!(point["alternatives_count"], 0);
        assert!(point["matchings_index"].as_u64().unwrap() < matchings.len() as u64);
    }
}

#[test]
fn osrm_errors_use_osrm_codes() {
    let error = |target: &str, code: &str| {
        let reply = get(target);
        let body = reply.json();
        assert_eq!(body["code"], code, "{target}: {body}");
        assert_eq!(reply.status, 400, "{target}");
        assert!(body["message"].is_string());
        body
    };
    error("/route/v1/driving/7.4,abc;7.5,43.7", "InvalidUrl");
    error(&format!("/route/v1/boat/{A};{C}"), "InvalidUrl");
    error(&format!("/route/v2/driving/{A};{C}"), "InvalidVersion");
    error(&format!("/tile/v1/driving/{A}"), "InvalidService");
    error(&format!("/route/v1/driving/{A};{C}?foo=1"), "InvalidQuery");
    error(
        &format!("/route/v1/driving/{A};{C}?steps=maybe"),
        "InvalidValue",
    );
    error(&format!("/route/v1/driving/{A}"), "InvalidOptions");
    error("/route/v1/driving/7.4,95;7.5,43.7", "InvalidValue");
    error("/route/v1/driving", "InvalidUrl");
    let body = error(&format!("/route/v1/driving/{A};{SEA}"), "NoSegment");
    assert_eq!(body["wayfarer_code"], "no_candidate");
    error(&format!("/nearest/v1/driving/{SEA}"), "NoSegment");
    error(&format!("/nearest/v1/driving/{A}?number=100"), "TooBig");
    let stops: Vec<String> = (0..13)
        .map(|index| format!("7.42,{}", 43.73 + index as f64 * 0.0005))
        .collect();
    error(&format!("/trip/v1/driving/{}", stops.join(";")), "TooBig");
    let posted = send(server(), "POST", &format!("/route/v1/driving/{A};{C}"), "");
    assert_eq!(posted.status, 405);
    assert_eq!(posted.json()["code"], "InvalidUrl");
}

#[test]
fn http_limits_chunked_bodies_and_cors() {
    // Larger than the shared server's 64 KiB body limit.
    let large = format!("{{\"pad\": \"{}\"}}", "x".repeat(70 * 1024));
    let reply = send(server(), "POST", "/v1/route", &large);
    assert_eq!(reply.status, 413);

    let body = json!({"point": point(A), "profile": "wheeled"}).to_string();
    let chunked = format!(
        "POST /v1/snap HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
        body.len()
    );
    let reply = send_raw(server(), chunked.as_bytes());
    // The interim 100 Continue comes first; then the answer.
    assert_eq!(reply.status, 100);
    let rest = String::from_utf8_lossy(&reply.body);
    assert!(rest.starts_with("HTTP/1.1 200 OK"), "{rest}");

    let preflight = send(server(), "OPTIONS", "/v1/route", "");
    assert_eq!(preflight.status, 204);
    assert_eq!(preflight.header("access-control-allow-origin"), Some("*"));
    assert!(
        preflight
            .header("access-control-allow-methods")
            .unwrap()
            .contains("POST")
    );

    let malformed = send_raw(server(), b"GARBAGE\r\n\r\n");
    assert_eq!(malformed.status, 400);
}

#[test]
fn clients_at_once_get_the_answers_one_gets() {
    let route = json!({
        "locations": [{ "point": point(A) }, { "point": point(C) }],
        "profile": "wheeled",
        "options": { "alternatives": { "requestedAlternativeCount": 2 } },
    });
    let places = [A, B, C].map(point);
    let matrix = json!({ "sources": places, "targets": places, "profile": "wheeled" });
    let ask = |index: usize| {
        let reply = match index % 3 {
            0 => post("/v1/route", route.clone()),
            1 => post("/v1/matrix", matrix.clone()),
            _ => get(&format!("/route/v1/driving/{A};{C}?steps=true")),
        };
        assert_eq!(reply.status, 200);
        let mut body = reply.json();
        drop_timings(&mut body);
        body
    };
    let alone = [ask(0), ask(1), ask(2)];
    std::thread::scope(|scope| {
        for client in 0..12 {
            let (ask, alone) = (&ask, &alone);
            scope.spawn(move || {
                for index in client..client + 6 {
                    assert_eq!(ask(index), alone[index % 3]);
                }
            });
        }
    });
}

/// Takes the durations a result's diagnostics carry out of it.
fn drop_timings(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, _| !name.ends_with("DurationNs"));
            fields.values_mut().for_each(drop_timings);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_timings),
        _ => {}
    }
}

#[test]
fn timeouts_cancel_requests_and_shutdown_stops_the_server() {
    let server = start(
        Settings {
            timeout: Some(Duration::ZERO),
            cors_origin: None,
        },
        Limits::default(),
    );
    let address = server.local_addr();
    let route = send(
        address,
        "POST",
        "/v1/route",
        &json!({"locations": [{"point": point(A)}, {"point": point(C)}], "profile": "wheeled"})
            .to_string(),
    );
    assert_eq!(route.status, 503);
    assert_eq!(route.json()["code"], "deadline_exceeded");
    assert!(route.header("access-control-allow-origin").is_none());
    let osrm = send(address, "GET", &format!("/route/v1/driving/{A};{C}"), "");
    assert_eq!(osrm.status, 503);
    assert_eq!(osrm.json()["code"], "Timeout");
    // Health needs no engine.
    assert_eq!(send(address, "GET", "/health", "").status, 200);

    server.shutdown();
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_err());
}
