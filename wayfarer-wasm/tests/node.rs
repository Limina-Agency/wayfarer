//! Every call of the module on the Monaco package, under Node
//! (`wasm-bindgen-test-runner`; scripts/wasm.sh runs them).
//!
//! The package is compiled natively beforehand and passed by path in
//! `WAYFARER_MONACO_MRT`. With `WAYFARER_NATIVE_RESULTS`, a directory of the
//! native CLI's answers to the same requests (`<call>.json`), each result
//! must equal the native one but for the time its steps took.
#![cfg(target_arch = "wasm32")]

use js_sys::{Reflect, Uint8Array};
use serde_json::Value;
use wasm_bindgen::prelude::*;
use wasm_bindgen_test::wasm_bindgen_test;
use wayfarer_wasm::Engine;

#[wasm_bindgen(inline_js = r#"
export function read_file(path) {
  const fs = process.getBuiltinModule("node:fs");
  return new Uint8Array(fs.readFileSync(path));
}
export function env_var(name) {
  return process.env[name] ?? undefined;
}
"#)]
extern "C" {
    fn read_file(path: &str) -> Uint8Array;
    fn env_var(name: &str) -> Option<String>;
}

const MONACO_INFO: &str = include_str!("../../fixtures/monaco-info.json");

fn package_bytes() -> Uint8Array {
    let path = env_var("WAYFARER_MONACO_MRT")
        .expect("WAYFARER_MONACO_MRT names the Monaco package (see scripts/wasm.sh)");
    read_file(&path)
}

fn engine() -> Engine {
    Engine::from_bytes(&package_bytes(), None).unwrap_or_else(|error| panic!("{}", text(&error)))
}

/// A request file of tests/requests as a JavaScript object.
fn request(json: &str) -> JsValue {
    js_sys::JSON::parse(json).unwrap()
}

fn text(value: &JsValue) -> String {
    if let Some(error) = value.dyn_ref::<js_sys::Error>() {
        return format!("{}: {}", error.name(), String::from(error.message()));
    }
    js_sys::JSON::stringify(value)
        .ok()
        .and_then(|text| text.as_string())
        .unwrap_or_default()
}

fn json(value: &JsValue) -> Value {
    serde_json::from_str(&text(value)).unwrap()
}

/// The `code` of a thrown `WayfarerError`.
fn code(error: &JsValue) -> String {
    let name = Reflect::get(error, &"name".into()).unwrap();
    assert_eq!(name.as_string().as_deref(), Some("WayfarerError"));
    Reflect::get(error, &"code".into())
        .unwrap()
        .as_string()
        .unwrap()
}

/// Drops the time each step took (`...DurationNs`), the only part of a
/// result that differs from run to run.
fn without_timings(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| !key.ends_with("DurationNs"));
            fields.values_mut().for_each(without_timings);
        }
        Value::Array(items) => items.iter_mut().for_each(without_timings),
        _ => {}
    }
}

/// Where `a` and `b` first differ, as a JSON path with both values.
fn first_difference(a: &Value, b: &Value, at: String) -> Option<String> {
    match (a, b) {
        (Value::Object(a_fields), Value::Object(b_fields)) => {
            for key in a_fields.keys().chain(b_fields.keys()) {
                let (Some(a), Some(b)) = (a_fields.get(key), b_fields.get(key)) else {
                    return Some(format!("{at}.{key}: present on one side only"));
                };
                if let Some(found) = first_difference(a, b, format!("{at}.{key}")) {
                    return Some(found);
                }
            }
            None
        }
        (Value::Array(a_items), Value::Array(b_items)) if a_items.len() == b_items.len() => a_items
            .iter()
            .zip(b_items)
            .enumerate()
            .find_map(|(index, (a, b))| first_difference(a, b, format!("{at}[{index}]"))),
        // JavaScript has one number type: `1.0` comes back as `1`.
        (Value::Number(a_number), Value::Number(b_number))
            if a_number.as_f64() == b_number.as_f64() =>
        {
            None
        }
        _ if a == b => None,
        _ => Some(format!("{at}: {a} (wasm) != {b} (native)")),
    }
}

/// `result` equals the native CLI's answer to the same request, when the
/// native answers are given.
fn same_as_native(call: &str, result: &JsValue) -> Value {
    let mut ours = json(result);
    without_timings(&mut ours);
    if let Some(dir) = env_var("WAYFARER_NATIVE_RESULTS") {
        let native = read_file(&format!("{dir}/{call}.json")).to_vec();
        let mut native: Value = serde_json::from_slice(&native).unwrap();
        without_timings(&mut native);
        if let Some(at) = first_difference(&ours, &native, String::new()) {
            panic!("{call}: the wasm result differs from the native one at {at}");
        }
    }
    ours
}

#[wasm_bindgen_test]
fn opens_the_package_from_bytes_and_reports_its_info() {
    let info = json(&engine().info().unwrap());
    let expected: Value = serde_json::from_str(MONACO_INFO).unwrap();
    assert_eq!(info["graphId"], "monaco");
    assert_eq!(info["datasetHash"], expected["datasetHash"]);
    assert_eq!(info["byteLen"], expected["byteLen"]);
    assert_eq!(info["validation"], "full");
    assert_eq!(info["memoryProfile"], "mobile");
    assert_eq!(info["quality"]["ready"], true);

    let desktop = Engine::from_bytes(
        &package_bytes(),
        Some(request(r#"{"memoryProfile": "desktop"}"#)),
    )
    .unwrap();
    assert_eq!(json(&desktop.info().unwrap())["memoryProfile"], "desktop");

    let versions = json(&Engine::versions().unwrap());
    assert_eq!(versions["readableFormats"], serde_json::json!([2, 3]));
}

#[wasm_bindgen_test]
fn routes_as_the_native_engine_does() {
    let engine = engine();
    let route = engine
        .route(request(include_str!("requests/route.json")), None)
        .unwrap();
    let route = same_as_native("route", &route);
    assert!(route["distanceM"].as_f64().unwrap() > 1000.0);
    assert_eq!(route["geojson"]["type"], "LineString");
    // A JSON string is a request too, with the same answer.
    let again = engine
        .route(include_str!("requests/route.json").into(), None)
        .unwrap();
    let mut again = json(&again);
    without_timings(&mut again);
    assert_eq!(again, route);
    // The steps were timed with the host's clock.
    let timed = json(
        &engine
            .route(request(include_str!("requests/route.json")), None)
            .unwrap(),
    );
    let diagnostics = &timed["segments"][0]["routed"]["diagnostics"];
    assert!(diagnostics["totalComputeDurationNs"].as_u64().unwrap() >= 1);
}

#[wasm_bindgen_test]
fn answers_matrix_nearest_trip_isochrone_snap_and_match() {
    let engine = engine();
    let matrix = engine
        .matrix(request(include_str!("requests/matrix.json")), None)
        .unwrap();
    let matrix = same_as_native("matrix", &matrix);
    assert_eq!(matrix["cells"].as_array().unwrap().len(), 4);

    let nearest = engine
        .nearest(request(include_str!("requests/nearest.json")), None)
        .unwrap();
    let nearest = same_as_native("nearest", &nearest);
    assert_eq!(nearest["hits"].as_array().unwrap().len(), 1);

    let trip = engine
        .trip(request(include_str!("requests/trip.json")), None)
        .unwrap();
    let trip = same_as_native("trip", &trip);
    assert_eq!(trip["order"].as_array().unwrap().len(), 3);

    let isochrone = engine
        .isochrone(request(include_str!("requests/isochrone.json")), None)
        .unwrap();
    let isochrone = same_as_native("isochrone", &isochrone);
    assert!(!isochrone["buckets"].as_array().unwrap().is_empty());

    let snap = engine
        .snap(request(include_str!("requests/snap.json")))
        .unwrap();
    let snap = same_as_native("snap", &snap);
    assert!(!snap["candidates"].as_array().unwrap().is_empty());

    let matched = engine
        .map_match(request(include_str!("requests/match.json")), None)
        .unwrap();
    let matched = same_as_native("match", &matched);
    assert!(matched["matchedSampleCount"].as_u64().unwrap() > 0);

    let area = engine
        .area_isochrone(
            request(
                r#"{"area": [{"lat": 43.7392, "lng": 7.4270}, {"lat": 43.7392, "lng": 7.4280},
                    {"lat": 43.7402, "lng": 7.4280}, {"lat": 43.7402, "lng": 7.4270}],
                    "profile": "on_foot", "contours": [{"contour": 120.0, "metric": "time_seconds"}]}"#,
            ),
            None,
        )
        .unwrap();
    assert!(!json(&area)["buckets"].as_array().unwrap().is_empty());

    let projected = engine
        .project(request(
            r#"{"geometryKind": "point", "points": [{"lat": 43.735, "lng": 7.421}], "projectionDistanceM": 30}"#,
        ))
        .unwrap();
    assert!(!json(&projected)["edgeIds"].as_array().unwrap().is_empty());
}

#[wasm_bindgen_test]
fn failures_throw_wayfarer_errors_with_the_engine_codes() {
    let engine = engine();
    let error = engine.route("{not json".into(), None).unwrap_err();
    assert_eq!(code(&error), "invalid_argument");
    let error = engine.route(JsValue::UNDEFINED, None).unwrap_err();
    assert_eq!(code(&error), "invalid_argument");

    // Far from every road of the package.
    let error = engine
        .route(
            request(
                r#"{"locations": [{"point": {"lat": 10.0, "lng": 10.0}}, {"point": {"lat": 43.729, "lng": 7.416}}], "profile": "wheeled"}"#,
            ),
            None,
        )
        .unwrap_err();
    assert_eq!(code(&error), "no_candidate");
    assert!(
        Reflect::get(&error, &"diagnostics".into())
            .unwrap()
            .is_object()
    );

    let error = engine
        .matrix(
            request(
                r#"{"sources": [{"lat": 91.0, "lng": 0.0}], "targets": [], "profile": "wheeled"}"#,
            ),
            None,
        )
        .unwrap_err();
    assert_eq!(code(&error), "invalid_request");

    // A deadline already passed, on the host's clock.
    let expired = Some(request(r#"{"timeoutMs": 0}"#));
    let error = engine
        .isochrone(
            request(include_str!("requests/isochrone.json")),
            expired.clone(),
        )
        .unwrap_err();
    assert_eq!(code(&error), "deadline_exceeded");
    let error = engine
        .matrix(request(include_str!("requests/matrix.json")), expired)
        .unwrap_err();
    assert_eq!(code(&error), "deadline_exceeded");
    let error = engine
        .nearest(
            request(include_str!("requests/nearest.json")),
            Some(request(r#"{"timeoutMs": -1}"#)),
        )
        .unwrap_err();
    assert_eq!(code(&error), "invalid_argument");
    // A generous one changes nothing.
    engine
        .trip(
            request(include_str!("requests/trip.json")),
            Some(request(r#"{"timeoutMs": 60000}"#)),
        )
        .unwrap();

    let mut bytes = package_bytes().to_vec();
    bytes[0] ^= 0xff;
    let error = Engine::from_bytes(&Uint8Array::from(&bytes[..]), None)
        .err()
        .unwrap();
    assert_eq!(code(&error), "invalid_package");
    let error = Engine::from_bytes(
        &package_bytes(),
        Some(request(r#"{"memoryProfile": "tiny"}"#)),
    )
    .err()
    .unwrap();
    assert_eq!(code(&error), "invalid_argument");
}
