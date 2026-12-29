//! The C ABI as a host calls it, on the synthetic short-road package.

use std::ffi::{CStr, CString, c_char};
use std::ptr;

use serde_json::{Value, json};
use wayfarer_ffi::*;

fn fixture() -> CString {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fixtures/routing/short_road.mrt"
    );
    CString::new(path).unwrap()
}

/// Takes ownership of a returned string and parses it.
fn take(text: *mut c_char) -> Value {
    assert!(!text.is_null());
    let value = serde_json::from_str(unsafe { CStr::from_ptr(text) }.to_str().unwrap()).unwrap();
    unsafe { wayfarer_string_free(text) };
    value
}

fn open() -> *mut WayfarerPackage {
    let path = fixture();
    let mut package = ptr::null_mut();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_open(path.as_ptr(), ptr::null(), &mut package, &mut out) };
    let info = take(out);
    assert_eq!(status, WAYFARER_OK, "{info}");
    assert_eq!(info["formatVersion"], 3);
    assert_eq!(info["costingModelVersion"], 1);
    package
}

fn call(
    function: unsafe extern "C" fn(*const WayfarerPackage, *const c_char, *mut *mut c_char) -> i32,
    package: *const WayfarerPackage,
    request: &str,
) -> (i32, Value) {
    let request = CString::new(request).unwrap();
    let mut out = ptr::null_mut();
    let status = unsafe { function(package, request.as_ptr(), &mut out) };
    (status, take(out))
}

#[test]
fn versions_describe_the_library() {
    assert_eq!(wayfarer_abi_version(), 1);
    let versions = take(wayfarer_versions());
    assert_eq!(versions["abi"], 1);
    // [min, max].
    assert_eq!(versions["readableFormats"], serde_json::json!([2, 3]));
    assert_eq!(versions["costingModel"], 1);
    let languages = versions["guidanceLanguages"].as_array().unwrap();
    assert_eq!(languages[0]["tag"], "en");
    assert!(languages.iter().any(|language| language["tag"] == "pl"
        && language["name"] == "Polski"
        && language["englishName"] == "Polish"));
}

#[test]
fn routes_matrices_and_isochrones_round_trip_as_json() {
    let package = open();
    let (status, route) = call(
        wayfarer_route,
        package,
        r#"{"locations": [{"point": {"lat": 52.0, "lng": 21.0002}}, {"point": {"lat": 52.0, "lng": 21.0018}}], "profile": "wheeled"}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{route}");
    assert!(route["distanceM"].as_f64().unwrap() > 100.0);

    let (status, matrix) = call(
        wayfarer_matrix,
        package,
        r#"{"sources": [{"lat": 52.0, "lng": 21.0002}], "targets": [{"lat": 52.0, "lng": 21.0018}], "profile": "wheeled"}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{matrix}");
    assert_eq!(matrix["cells"].as_array().unwrap().len(), 1);

    let (status, isochrone) = call(
        wayfarer_isochrone,
        package,
        r#"{"origin": {"lat": 52.0, "lng": 21.0002}, "profile": "wheeled", "contours": [{"contour": 60.0, "metric": "time_seconds"}]}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{isochrone}");

    let (status, area) = call(wayfarer_area_isochrone, package, AREA_ISOCHRONE);
    assert_eq!(status, WAYFARER_OK, "{area}");
    assert_eq!(area["areaEdgeCount"], 2, "{area}");
    let (status, error) = call(
        wayfarer_area_isochrone,
        package,
        r#"{"area": [{"lat": 52.001, "lng": 21.0005}, {"lat": 52.001, "lng": 21.001}, {"lat": 52.0015, "lng": 21.001}], "profile": "wheeled", "contours": [{"contour": 60.0, "metric": "time_seconds"}]}"#,
    );
    assert_eq!(status, WAYFARER_ROUTE_ERROR, "{error}");
    assert_eq!(error["code"], "no_candidate", "{error}");

    let mut out = ptr::null_mut();
    assert_eq!(unsafe { wayfarer_info(package, &mut out) }, WAYFARER_OK);
    assert_eq!(take(out)["edgeCount"], 2);
    unsafe { wayfarer_close(package) };
}

/// Traffic speeds ride a JSON request inline, evaluated at its
/// `departureAtMs` in the package's local time.
#[test]
fn requests_carry_traffic_speeds_inline() {
    let package = open();
    let route = |extra: &str| {
        call(
            wayfarer_route,
            package,
            &format!(
                r#"{{"locations": [{{"point": {{"lat": 52.0, "lng": 21.0002}}}}, {{"point": {{"lat": 52.0, "lng": 21.0018}}}}], "profile": "wheeled"{extra}}}"#
            ),
        )
    };
    let speeds = r#", "trafficSpeeds": {"rules": [{"roadClasses": ["motorway", "primary", "secondary", "tertiary", "residential", "track", "path", "other"], "speedKph": 5, "times": [{"days": "Mo-Fr", "start": "07:00", "end": "09:00"}]}]}"#;
    let (status, free) = route("");
    assert_eq!(status, WAYFARER_OK, "{free}");
    // Tuesday 2026-12-08, 08:00 and 12:00 UTC (the package has no zone).
    let (status, peak) = route(&format!(r#"{speeds}, "departureAtMs": 1796716800000"#));
    assert_eq!(status, WAYFARER_OK, "{peak}");
    let (status, noon) = route(&format!(r#"{speeds}, "departureAtMs": 1796731200000"#));
    assert_eq!(status, WAYFARER_OK, "{noon}");
    assert!(peak["durationS"].as_f64() > free["durationS"].as_f64());
    assert_eq!(noon["durationS"], free["durationS"]);
    // Bands without a time, and a rule without a selector, are refused.
    let (status, error) = route(speeds);
    assert_ne!(status, WAYFARER_OK, "{error}");
    assert_eq!(error["code"], "invalid_request", "{error}");
    let (status, error) = route(r#", "trafficSpeeds": {"rules": [{"factor": 0.5}]}"#);
    assert_ne!(status, WAYFARER_OK, "{error}");
    assert!(
        error["message"].as_str().unwrap().contains("selector"),
        "{error}"
    );
    unsafe { wayfarer_close(package) };
}

#[test]
fn failures_carry_a_status_and_a_code() {
    let package = open();
    let (status, error) = call(wayfarer_route, package, "{not json");
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT);
    assert_eq!(error["code"], "invalid_argument");

    let (status, error) = call(
        wayfarer_route,
        package,
        r#"{"locations": [{"point": {"lat": 10.0, "lng": 10.0}}, {"point": {"lat": 52.0, "lng": 21.0018}}], "profile": "wheeled"}"#,
    );
    assert_eq!(status, WAYFARER_ROUTE_ERROR);
    assert_eq!(error["code"], "no_candidate");
    assert!(error["diagnostics"].is_object());

    let (status, error) = call(wayfarer_route, ptr::null(), "{}");
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    unsafe { wayfarer_close(package) };

    let missing = CString::new("/nonexistent/routing.mrt").unwrap();
    let mut handle = ptr::null_mut();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_open(missing.as_ptr(), ptr::null(), &mut handle, &mut out) };
    assert_eq!(status, WAYFARER_PACKAGE_ERROR);
    assert_eq!(take(out)["code"], "not_found");
    assert!(handle.is_null());

    let options = CString::new(r#"{"memoryProfile": "tiny"}"#).unwrap();
    let path = fixture();
    let status = unsafe { wayfarer_open(path.as_ptr(), options.as_ptr(), &mut handle, &mut out) };
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT);
    take(out);

    // Null strings and handles are ignored.
    unsafe {
        wayfarer_string_free(ptr::null_mut());
        wayfarer_close(ptr::null_mut());
    }
}

/// `value` without its `...DurationNs` timings, which differ run to run.
fn without_timings(mut value: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.retain(|key, _| !key.ends_with("DurationNs"));
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut value);
    value
}

/// With `warmUp`, the open returns at once and routes come out the same,
/// during the warm-up and after it; closing during it is safe.
#[test]
fn a_warmed_up_open_routes_as_a_plain_one() {
    let route = r#"{"locations": [{"point": {"lat": 52.0, "lng": 21.0002}}, {"point": {"lat": 52.0, "lng": 21.0018}}], "profile": "wheeled"}"#;
    let plain = open();
    let (status, expected) = call(wayfarer_route, plain, route);
    assert_eq!(status, WAYFARER_OK, "{expected}");
    unsafe { wayfarer_close(plain) };
    let path = fixture();
    for options in [
        r#"{"warmUp": true}"#,
        r#"{"warmUp": true, "memoryProfile": "mobile"}"#,
        r#"{"warmUp": false}"#,
    ] {
        let options = CString::new(options).unwrap();
        let mut package = ptr::null_mut();
        let mut out = ptr::null_mut();
        let status =
            unsafe { wayfarer_open(path.as_ptr(), options.as_ptr(), &mut package, &mut out) };
        assert_eq!(status, WAYFARER_OK);
        assert_eq!(take(out)["edgeCount"], 2);
        let (status, got) = call(wayfarer_route, package, route);
        assert_eq!(status, WAYFARER_OK, "{got}");
        assert_eq!(
            without_timings(got),
            without_timings(expected.clone()),
            "{options:?}"
        );
        unsafe { wayfarer_close(package) };
    }
    // Closed before the warm-up could end.
    let options = CString::new(r#"{"warmUp": true}"#).unwrap();
    let mut package = ptr::null_mut();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_open(path.as_ptr(), options.as_ptr(), &mut package, &mut out) };
    assert_eq!(status, WAYFARER_OK);
    take(out);
    unsafe { wayfarer_close(package) };
}

/// The memory budget comes from the memory profile unless the open sets
/// it, and the info reports it with what the package holds.
#[test]
fn the_open_sets_the_memory_budget() {
    let path = fixture();
    for (options, budget) in [
        ("{}", Value::Null),
        (r#"{"memoryProfile": "mobile"}"#, Value::from(64u64 << 20)),
        (
            r#"{"memoryProfile": "mobile", "memoryBudgetBytes": 0}"#,
            Value::from(0),
        ),
        (r#"{"memoryBudgetBytes": 1048576}"#, Value::from(1u64 << 20)),
    ] {
        let options_c = CString::new(options).unwrap();
        let mut package = ptr::null_mut();
        let mut out = ptr::null_mut();
        let status =
            unsafe { wayfarer_open(path.as_ptr(), options_c.as_ptr(), &mut package, &mut out) };
        let info = take(out);
        assert_eq!(status, WAYFARER_OK, "{info}");
        assert_eq!(info["memory"]["budgetBytes"], budget, "{options}");
        let (status, route) = call(wayfarer_route, package, ROUTE);
        assert_eq!(status, WAYFARER_OK, "{route}");
        let mut out = ptr::null_mut();
        assert_eq!(unsafe { wayfarer_info(package, &mut out) }, WAYFARER_OK);
        let info = take(out);
        assert!(info["memory"]["totalBytes"].is_u64(), "{info}");
        if budget == 0 {
            assert_eq!(info["memory"]["budgetedBytes"], 0, "{info}");
        }
        unsafe { wayfarer_close(package) };
    }
}

/// The open sets the memory matrices may prepare themselves in, and the info
/// reports what they keep.
#[test]
fn the_open_limits_what_matrices_prepare() {
    let path = fixture();
    for (options, prepares) in [
        ("{}", true),
        (r#"{"matrixPreparationBytes": 0}"#, false),
        (r#"{"memoryProfile": "mobile"}"#, false),
        (
            r#"{"memoryProfile": "mobile", "matrixPreparationBytes": 1073741824,
                "memoryBudgetBytes": 1073741824}"#,
            true,
        ),
    ] {
        let options_c = CString::new(options).unwrap();
        let mut package = ptr::null_mut();
        let mut out = ptr::null_mut();
        let status =
            unsafe { wayfarer_open(path.as_ptr(), options_c.as_ptr(), &mut package, &mut out) };
        let info = take(out);
        assert_eq!(status, WAYFARER_OK, "{info}");
        assert_eq!(info["memory"]["matrixTurnBytes"], 0, "{info}");
        // Large enough to pay for a metric of the small fixture.
        let points = (0..40)
            .map(|at| {
                let lng = 21.0002 + 0.0016 * f64::from(at) / 40.0;
                format!(r#"{{"lat": 52.0, "lng": {lng}}}"#)
            })
            .collect::<Vec<_>>()
            .join(",");
        let request = format!(
            r#"{{"sources": [{points}], "targets": [{points}], "profile": "wheeled",
                "includeEdgeIds": false}}"#
        );
        let (status, matrix) = call(wayfarer_matrix, package, &request);
        assert_eq!(status, WAYFARER_OK, "{matrix}");
        let mut out = ptr::null_mut();
        assert_eq!(unsafe { wayfarer_info(package, &mut out) }, WAYFARER_OK);
        let info = take(out);
        let kept = info["memory"]["matrixTurnBytes"].as_u64().unwrap();
        assert_eq!(kept > 0, prepares, "{options}: {info}");
        unsafe { wayfarer_close(package) };
    }
}

#[test]
fn verify_hashes_every_section() {
    let path = fixture();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_verify(path.as_ptr(), &mut out) };
    let verification = take(out);
    assert_eq!(status, WAYFARER_OK, "{verification}");
    assert!(verification["sections"].as_array().unwrap().len() > 50);
}

/// A verify's trust token opens the same file with a trusted open; a token
/// that doesn't match opens with every check, and a malformed option is an
/// invalid argument.
#[test]
fn a_verified_package_opens_trusted() {
    let path = fixture();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_verify(path.as_ptr(), &mut out) };
    let verification = take(out);
    assert_eq!(status, WAYFARER_OK, "{verification}");
    let token = verification["trustToken"].as_str().unwrap().to_string();
    let open_with = |options: Value| {
        let options = CString::new(options.to_string()).unwrap();
        let mut package = ptr::null_mut();
        let mut out = ptr::null_mut();
        let status =
            unsafe { wayfarer_open(path.as_ptr(), options.as_ptr(), &mut package, &mut out) };
        let info = take(out);
        if status == WAYFARER_OK {
            unsafe { wayfarer_close(package) };
        }
        (status, info)
    };
    for (options, validation) in [
        (json!({}), "full"),
        (json!({"validation": "full"}), "full"),
        (json!({"validation": {"trusted": token}}), "trusted"),
        (
            json!({"validation": {"trusted": format!("{token}0")}}),
            "full",
        ),
    ] {
        let (status, info) = open_with(options.clone());
        assert_eq!(status, WAYFARER_OK, "{info}");
        assert_eq!(info["validation"], validation, "{options}");
    }
    for options in [
        json!({"validation": "trusted"}),
        json!({"validation": {"trusted": 7}}),
        json!({"validation": {"partial": token}}),
    ] {
        let (status, error) = open_with(options.clone());
        assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{options}: {error}");
    }
}

/// A package under a path that is not ASCII opens and verifies from its
/// UTF-8 bytes, and on Windows from UTF-16 through the `_w` calls.
#[test]
fn packages_open_from_non_ascii_paths() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Łódź ścieżka");
    std::fs::create_dir(&folder).unwrap();
    let copy = folder.join("pakiet.mrt");
    std::fs::copy(fixture().to_str().unwrap(), &copy).unwrap();

    let utf8 = CString::new(copy.to_str().unwrap()).unwrap();
    let mut package = ptr::null_mut();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_open(utf8.as_ptr(), ptr::null(), &mut package, &mut out) };
    let info = take(out);
    assert_eq!(status, WAYFARER_OK, "{info}");
    let (status, route) = call(wayfarer_route, package, ROUTE);
    assert_eq!(status, WAYFARER_OK, "{route}");
    unsafe { wayfarer_close(package) };
    let status = unsafe { wayfarer_verify(utf8.as_ptr(), &mut out) };
    let verified = take(out);
    assert_eq!(status, WAYFARER_OK, "{verified}");
    // Format 3: the dataset hash is the identity hash, apart from the
    // content hash (the root checksum).
    assert_ne!(info["contentHash"], info["datasetHash"]);
    assert_eq!(verified["datasetHash"], info["datasetHash"]);
    assert_eq!(verified["contentHash"], info["contentHash"]);

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = copy.as_os_str().encode_wide().chain([0]).collect();
        let mut package = ptr::null_mut();
        let status = unsafe { wayfarer_open_w(wide.as_ptr(), ptr::null(), &mut package, &mut out) };
        let wide_info = take(out);
        assert_eq!(status, WAYFARER_OK, "{wide_info}");
        assert_eq!(wide_info["datasetHash"], info["datasetHash"]);
        unsafe { wayfarer_close(package) };
        let status = unsafe { wayfarer_verify_w(wide.as_ptr(), &mut out) };
        assert_eq!(status, WAYFARER_OK, "{}", take(out));
        let status = unsafe { wayfarer_open_w(ptr::null(), ptr::null(), &mut package, &mut out) };
        assert_eq!(status, WAYFARER_INVALID_ARGUMENT);
        take(out);
    }
}

const ROUTE: &str = r#"{"locations": [{"point": {"lat": 52.0, "lng": 21.0002}}, {"point": {"lat": 52.0, "lng": 21.0018}}], "profile": "wheeled"}"#;
const MATRIX: &str = r#"{"sources": [{"lat": 52.0, "lng": 21.0002}], "targets": [{"lat": 52.0, "lng": 21.0018}], "profile": "wheeled"}"#;
const ISOCHRONE: &str = r#"{"origin": {"lat": 52.0, "lng": 21.0002}, "profile": "wheeled", "contours": [{"contour": 60.0, "metric": "time_seconds"}]}"#;
const AREA_ISOCHRONE: &str = r#"{"area": [{"lat": 51.9995, "lng": 21.0005}, {"lat": 51.9995, "lng": 21.001}, {"lat": 52.0005, "lng": 21.001}, {"lat": 52.0005, "lng": 21.0005}], "profile": "wheeled", "direction": "reverse", "contours": [{"contour": 60.0, "metric": "time_seconds"}]}"#;
const WORKFLOW: &str = r#"{"locations": [{"point": {"lat": 52.0, "lng": 21.0002}}, {"point": {"lat": 52.00004, "lng": 21.0006}}, {"point": {"lat": 52.0, "lng": 21.0018}}], "legs": ["routed", "routed"], "profile": "wheeled", "options": {"maxCorrelationDistanceM": 25}}"#;
const MAP_MATCH: &str = r#"{"samples": [{"position": {"lat": 52.0, "lng": 21.0003}}, {"position": {"lat": 52.0, "lng": 21.0009}}, {"position": {"lat": 52.0, "lng": 21.0015}}], "profile": "wheeled"}"#;

type CancellableCall = unsafe extern "C" fn(
    *const WayfarerPackage,
    *const c_char,
    *const WayfarerCancelToken,
    *mut *mut c_char,
) -> i32;

fn call_with_cancel(
    function: CancellableCall,
    package: *const WayfarerPackage,
    request: &str,
    cancel: *const WayfarerCancelToken,
) -> (i32, Value) {
    let request = CString::new(request).unwrap();
    let mut out = ptr::null_mut();
    let status = unsafe { function(package, request.as_ptr(), cancel, &mut out) };
    (status, take(out))
}

const NEAREST: &str = r#"{"source": {"lat": 52.0, "lng": 21.0002}, "targets": [{"lat": 52.0, "lng": 21.0018}, {"lat": 52.0, "lng": 21.0009}], "k": 1, "profile": "wheeled"}"#;

const OPTIMIZE_TRIP: &str = r#"{"stops": [{"lat": 52.0, "lng": 21.0002}, {"lat": 52.0, "lng": 21.0018}, {"lat": 52.0, "lng": 21.0009}], "profile": "wheeled", "end": "any"}"#;

/// The second street closed between the source and the target.
const SCENARIO: &str = r#"{"base": {"matrix": {"sources": [{"lat": 52.0, "lng": 21.0002}], "targets": [{"lat": 52.0, "lng": 21.0018}, {"lat": 52.0, "lng": 21.0006}], "profile": "wheeled"}}, "overlays": [{"geometryKind": "polygon", "points": [{"lat": 51.9995, "lng": 21.0013}, {"lat": 51.9995, "lng": 21.0016}, {"lat": 52.0005, "lng": 21.0016}, {"lat": 52.0005, "lng": 21.0013}], "policy": "no_go", "projectionDistanceM": 1}]}"#;

const CRITICALITY: &str = r#"{"origins": [{"lat": 52.0, "lng": 21.0002}], "destinations": [{"lat": 52.0, "lng": 21.0018}, {"lat": 52.0, "lng": 21.0006}], "profile": "wheeled", "candidates": {"geometries": [{"id": "second street", "geometryKind": "point", "points": [{"lat": 52.0, "lng": 21.0015}], "projectionDistanceM": 5}]}}"#;

const CANCELLABLE: [(&str, CancellableCall, &str); 10] = [
    ("route", wayfarer_route_with_cancel, ROUTE),
    ("matrix", wayfarer_matrix_with_cancel, MATRIX),
    ("isochrone", wayfarer_isochrone_with_cancel, ISOCHRONE),
    (
        "area isochrone",
        wayfarer_area_isochrone_with_cancel,
        AREA_ISOCHRONE,
    ),
    ("workflow", wayfarer_route_with_cancel, WORKFLOW),
    ("map match", wayfarer_map_match, MAP_MATCH),
    ("nearest", wayfarer_nearest, NEAREST),
    ("optimize trip", wayfarer_optimize_trip, OPTIMIZE_TRIP),
    ("scenario", wayfarer_scenario, SCENARIO),
    ("criticality", wayfarer_criticality, CRITICALITY),
];

/// A result's warnings as `(code, path)`.
fn warning_paths(result: &Value) -> Vec<(&str, &str)> {
    result["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|warning| {
            (
                warning["code"].as_str().unwrap(),
                warning["path"].as_str().unwrap(),
            )
        })
        .collect()
}

#[test]
fn hazard_scenarios_and_criticality_scans_round_trip_as_json() {
    let package = open();
    let (status, scenario) = call_with_cancel(wayfarer_scenario, package, SCENARIO, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{scenario}");
    assert_eq!(scenario["kind"], "matrix");
    assert_eq!(scenario["overlaySets"], json!([]));
    let cells = scenario["matrix"]["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 2);
    assert_eq!(cells[0]["status"], "cut_off", "{scenario}");
    assert_eq!(cells[0]["before"]["status"], "reachable");
    // The fixture is one road: closing it cuts off both targets.
    assert_eq!(cells[1]["status"], "cut_off", "{scenario}");
    assert_eq!(scenario["matrix"]["summary"]["cutOffCount"], 2);

    let (status, scan) = call_with_cancel(wayfarer_criticality, package, CRITICALITY, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{scan}");
    assert_eq!(scan["complete"], true);
    let candidate = &scan["candidates"][0];
    assert_eq!(candidate["rank"], 1);
    assert_eq!(candidate["id"], "second street");
    assert_eq!(candidate["cutOffPairCount"], 2, "{scan}");
    assert!(!candidate["geometry"].as_array().unwrap().is_empty());

    // Unknown keys and deprecated values are found beside the overlay sets,
    // in the engine request's fields and in the base query.
    let noisy = SCENARIO
        .replacen(
            '{',
            r#"{"apiVersion": 1, "colour": "red", "overlaySets": [], "#,
            1,
        )
        .replace(
            r#""profile": "wheeled""#,
            r#""profile": "default", "hue": 1"#,
        );
    let (status, scenario) = call_with_cancel(wayfarer_scenario, package, &noisy, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{scenario}");
    assert_eq!(
        warning_paths(&scenario),
        [
            ("unknown_key", "colour"),
            ("unknown_key", "base.matrix.hue"),
            ("deprecated", "base.matrix.profile"),
        ],
        "{scenario}"
    );
    let noisy = CRITICALITY.replacen('{', r#"{"colour": "red", "overlaySets": [], "#, 1);
    let (status, scan) = call_with_cancel(wayfarer_criticality, package, &noisy, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{scan}");
    assert_eq!(warning_paths(&scan), [("unknown_key", "colour")], "{scan}");

    // A malformed request, and one beyond the limits.
    let (status, error) = call_with_cancel(
        wayfarer_scenario,
        package,
        r#"{"base": {"route": {}}}"#,
        ptr::null(),
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    let (status, error) = call_with_cancel(
        wayfarer_criticality,
        package,
        &CRITICALITY.replace(r#""profile""#, r#""maxCandidates": 10001, "profile""#),
        ptr::null(),
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    assert_eq!(error["code"], "request_too_large");
    unsafe { wayfarer_close(package) };
}

#[test]
fn cancel_tokens_stop_every_request_that_takes_one() {
    let package = open();
    let live = wayfarer_cancel_token_new(0);
    let cancelled = wayfarer_cancel_token_new(0);
    let expiring = wayfarer_cancel_token_new(1);
    assert!(!live.is_null() && !cancelled.is_null() && !expiring.is_null());
    unsafe {
        wayfarer_cancel_token_cancel(cancelled);
        // Cancelling twice, or a null token, is harmless.
        wayfarer_cancel_token_cancel(cancelled);
        wayfarer_cancel_token_cancel(ptr::null());
    }
    std::thread::sleep(std::time::Duration::from_millis(5));
    for (name, function, request) in CANCELLABLE {
        for cancel in [ptr::null(), live.cast_const()] {
            let (status, result) = call_with_cancel(function, package, request, cancel);
            assert_eq!(status, WAYFARER_OK, "{name}: {result}");
        }
        let (status, error) = call_with_cancel(function, package, request, cancelled);
        assert_eq!(status, WAYFARER_CANCELLED, "{name}: {error}");
        assert_eq!(error["code"], "cancelled", "{name}");
        let (status, error) = call_with_cancel(function, package, request, expiring);
        assert_eq!(status, WAYFARER_CANCELLED, "{name}: {error}");
        assert_eq!(error["code"], "deadline_exceeded", "{name}");
    }
    // A cancelled route still reports its diagnostics; a workflow, its leg.
    let (_, error) = call_with_cancel(wayfarer_route_with_cancel, package, ROUTE, cancelled);
    assert!(error["diagnostics"].is_object());
    let (_, error) = call_with_cancel(wayfarer_route_with_cancel, package, WORKFLOW, cancelled);
    assert_eq!(error["segmentIndex"], 0);
    // A timeout beyond the clock's range never passes.
    let distant = wayfarer_cancel_token_new(u64::MAX);
    let (status, route) = call_with_cancel(wayfarer_route_with_cancel, package, ROUTE, distant);
    assert_eq!(status, WAYFARER_OK, "{route}");
    unsafe {
        wayfarer_cancel_token_free(distant);
        wayfarer_cancel_token_free(live);
        wayfarer_cancel_token_free(cancelled);
        wayfarer_cancel_token_free(expiring);
        wayfarer_cancel_token_free(ptr::null_mut());
        wayfarer_close(package);
    }
}

#[test]
fn a_token_is_cancelled_from_another_thread() {
    // Raw pointers are not `Send`; the header makes tokens shareable.
    struct Shared(*mut WayfarerCancelToken);
    unsafe impl Send for Shared {}
    let package = open();
    let cancel = wayfarer_cancel_token_new(0);
    let shared = Shared(cancel);
    std::thread::spawn(move || {
        let shared = shared;
        unsafe { wayfarer_cancel_token_cancel(shared.0) };
    })
    .join()
    .unwrap();
    let (status, error) = call_with_cancel(wayfarer_route_with_cancel, package, ROUTE, cancel);
    assert_eq!(status, WAYFARER_CANCELLED, "{error}");
    unsafe {
        wayfarer_cancel_token_free(cancel);
        wayfarer_close(package);
    }
}

#[test]
fn workflows_route_waypoints_as_camel_case_json() {
    let package = open();
    let (status, workflow) =
        call_with_cancel(wayfarer_route_with_cancel, package, WORKFLOW, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{workflow}");
    assert_eq!(workflow["segments"].as_array().unwrap().len(), 2);
    // Each routed segment is a LegResult.
    assert!(
        workflow["segments"][0]["routed"]["distanceM"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    assert!(workflow["distanceM"].as_f64().unwrap() > 100.0);
    assert_eq!(workflow["diagnostics"]["segmentCount"], 2);
    assert_eq!(workflow["alternatives"], "not_requested");
    assert_eq!(workflow["locationMatches"].as_array().unwrap().len(), 3);
    assert!(workflow["sourceId"].is_string());
    assert_eq!(workflow["revision"].as_str().unwrap().len(), 64);

    let (status, error) = call_with_cancel(
        wayfarer_route_with_cancel,
        package,
        r#"{"locations": [], "legs": [], "profile": "wheeled"}"#,
        ptr::null(),
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    let far = WORKFLOW.replace("21.0018", "10.0");
    let (status, error) = call_with_cancel(wayfarer_route_with_cancel, package, &far, ptr::null());
    assert_eq!(status, WAYFARER_ROUTE_ERROR, "{error}");
    assert_eq!(error["code"], "no_candidate");
    assert_eq!(error["segmentIndex"], 1);
    unsafe { wayfarer_close(package) };
}

#[test]
fn traces_map_match_to_the_road() {
    let package = open();
    let (status, matched) = call_with_cancel(wayfarer_map_match, package, MAP_MATCH, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{matched}");
    assert_eq!(matched["sampleCount"], 3);
    assert_eq!(matched["matchedSampleCount"], 3);
    assert!(!matched["matchedEdgeIds"].as_array().unwrap().is_empty());

    for (request, status, code) in [
        (
            r#"{"samples": [], "profile": "wheeled"}"#,
            WAYFARER_INVALID_ARGUMENT,
            "invalid_argument",
        ),
        (
            r#"{"samples": [{"position": {"lat": 10.0, "lng": 10.0}}], "profile": "wheeled"}"#,
            WAYFARER_ROUTE_ERROR,
            "no_match",
        ),
        (
            r#"{"samples": [], "profile": "wheeled", "unknown": 1}"#,
            WAYFARER_INVALID_ARGUMENT,
            "invalid_argument",
        ),
    ] {
        let (actual, error) = call_with_cancel(wayfarer_map_match, package, request, ptr::null());
        assert_eq!(actual, status, "{error}");
        assert_eq!(error["code"], code);
    }
    unsafe { wayfarer_close(package) };
}

fn prepare(route_json: &str) -> (i32, *mut WayfarerNavigationRoute, Value) {
    let route_json = CString::new(route_json).unwrap();
    let mut route = ptr::null_mut();
    let mut out = ptr::null_mut();
    let status =
        unsafe { wayfarer_navigation_route_new(route_json.as_ptr(), &mut route, &mut out) };
    (status, route, take(out))
}

fn progress(route: *const WayfarerNavigationRoute, request: &str) -> (i32, Value) {
    let request = CString::new(request).unwrap();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_navigation_progress(route, request.as_ptr(), &mut out) };
    (status, take(out))
}

#[test]
fn navigation_progress_follows_a_prepared_route() {
    let package = open();
    let (status, route) = call(wayfarer_route, package, ROUTE);
    assert_eq!(status, WAYFARER_OK, "{route}");
    unsafe { wayfarer_close(package) };

    // Prepared from the route as the route call returned it; no package needed.
    let (status, prepared, info) = prepare(&serde_json::json!({ "route": route }).to_string());
    assert_eq!(status, WAYFARER_OK, "{info}");
    assert!(info["geometryPointCount"].as_u64().unwrap() >= 2);

    let (status, first) = progress(
        prepared,
        r#"{"sample": {"position": {"lat": 52.0, "lng": 21.0006}, "sampledAtMs": 1000}}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{first}");
    assert_eq!(first["status"], "on_route");
    let along = first["distanceAlongRouteMeters"].as_f64().unwrap();
    assert!(along > 0.0, "{first}");

    // The next sample continues from the previous progress.
    let request = serde_json::json!({
        "sample": {"position": {"lat": 52.0, "lng": 21.0012}, "sampledAtMs": 6000,
                   "speedMetersPerSecond": 10.0},
        "previous": first,
        "options": {"arrivalThresholdMeters": 5.0},
    });
    let (status, second) = progress(prepared, &request.to_string());
    assert_eq!(status, WAYFARER_OK, "{second}");
    assert!(second["distanceAlongRouteMeters"].as_f64().unwrap() > along);
    assert!(
        second["distanceRemainingMeters"].as_f64().unwrap()
            < first["distanceRemainingMeters"].as_f64().unwrap()
    );
    // The last prompt before the end was due with the first sample, and is
    // given once.
    assert_eq!(first["voicePrompt"]["stage"], "now", "{first}");
    assert!(second.get("voicePrompt").is_none(), "{second}");
    assert_eq!(second["lastVoicePrompt"], first["lastVoicePrompt"]);

    let (status, error) = progress(prepared, r#"{"position": {}}"#);
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    let (status, error) = progress(
        ptr::null(),
        r#"{"sample": {"position": {"lat": 52.0, "lng": 21.0}}}"#,
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    unsafe { wayfarer_navigation_route_free(prepared) };

    // A RouteNavigationInput directly.
    let (status, prepared, _) = prepare(
        r#"{"input": {"geometry": [{"lat": 52.0, "lng": 21.0002}, {"lat": 52.0, "lng": 21.0018}]}}"#,
    );
    assert_eq!(status, WAYFARER_OK);
    let (status, arrived) = progress(
        prepared,
        r#"{"sample": {"position": {"lat": 52.0, "lng": 21.0018}}}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{arrived}");
    assert_eq!(arrived["arrived"], true);
    unsafe { wayfarer_navigation_route_free(prepared) };

    // Neither or both sources, or a degenerate route, write no handle.
    for bad in [
        "{}".to_string(),
        serde_json::json!({ "route": route, "input": {"geometry": []} }).to_string(),
        r#"{"input": {"geometry": [{"lat": 52.0, "lng": 21.0}]}}"#.to_string(),
    ] {
        let (status, prepared, error) = prepare(&bad);
        assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
        assert!(prepared.is_null());
    }
    unsafe { wayfarer_navigation_route_free(ptr::null_mut()) };
}

/// `geometryFormat` and `include` through the C ABI, and navigation from
/// the lean route as it came back.
#[test]
fn lean_routes_encode_geometry_and_still_navigate() {
    let package = open();
    let lean = ROUTE.replace(
        r#""profile": "wheeled""#,
        r#""profile": "wheeled", "geometryFormat": "polyline6", "include": []"#,
    );
    let (status, route) = call(wayfarer_route, package, &lean);
    assert_eq!(status, WAYFARER_OK, "{route}");
    assert_eq!(route["geometry"], serde_json::json!([]));
    assert_eq!(route["segments"], serde_json::json!([]));
    assert_eq!(route["edgeAttributions"], serde_json::json!([]));
    assert_eq!(route["include"], serde_json::json!([]));
    assert_eq!(route["segmentSummaries"][0]["mode"], "routed");
    let points = wayfarer::decode_polyline6(route["polyline6"].as_str().unwrap()).unwrap();
    assert!(points.len() >= 2);
    let (status, error) = call(
        wayfarer_route,
        package,
        &ROUTE.replace(
            r#""profile": "wheeled""#,
            r#""profile": "wheeled", "include": ["nope"]"#,
        ),
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    unsafe { wayfarer_close(package) };

    let (status, prepared, info) = prepare(&serde_json::json!({ "route": route }).to_string());
    assert_eq!(status, WAYFARER_OK, "{info}");
    assert_eq!(info["geometryPointCount"], points.len());
    let (status, first) = progress(
        prepared,
        r#"{"sample": {"position": {"lat": 52.0, "lng": 21.0006}, "sampledAtMs": 1000}}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{first}");
    assert_eq!(first["status"], "on_route");
    unsafe { wayfarer_navigation_route_free(prepared) };

    let (status, prepared, info) =
        prepare(&serde_json::json!({ "input": { "polyline6": route["polyline6"] } }).to_string());
    assert_eq!(status, WAYFARER_OK, "{info}");
    unsafe { wayfarer_navigation_route_free(prepared) };
    let (status, prepared, error) = prepare(r#"{"input": {"polyline6": "_izlh"}}"#);
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    assert!(prepared.is_null());
}

/// SAR through the C ABI: the package info lists what is available and the
/// minimum factors, an invalid surcharge is an invalid argument, and R1, R2,
/// R3 and R5 route with their report; qualified access is on every route.
/// (`sar_unavailable` is tested by the engine.)
#[test]
fn sar_requests_report_capability_and_typed_failures() {
    let package = open();
    let mut out = ptr::null_mut();
    assert_eq!(unsafe { wayfarer_info(package, &mut out) }, WAYFARER_OK);
    let info = take(out);
    let capability = &info["sarCapability"];
    assert_eq!(capability["unavailable"], serde_json::json!([]));
    assert_eq!(
        capability["available"],
        serde_json::json!([
            "legal_access",
            "wrong_way",
            "turn_restrictions",
            "barriers",
            "vehicle_on_paths",
            "conditional",
            "off_network"
        ])
    );
    assert_eq!(capability["legalAccessMinFactor"], 1.2);
    assert_eq!(capability["wrongWayMinFactor"], 2.0);
    assert_eq!(capability["vehicleOnPathsMinFactor"], 3.0);
    let route = |sar: &str| {
        call(
            wayfarer_route,
            package,
            &format!(
                r#"{{"locations": [{{"point": {{"lat": 52.0, "lng": 21.0002}}}}, {{"point": {{"lat": 52.0, "lng": 21.0018}}}}],
                    "profile": "wheeled", "options": {{"sar": {sar}}}}}"#
            ),
        )
    };
    let (status, result) =
        route(r#"{"relaxations": {"vehicleOnPaths": {"unknownWidth": "allow"}}}"#);
    assert_eq!(status, WAYFARER_OK, "{result}");
    assert_eq!(
        result["sar"]["enabled"],
        serde_json::json!(["vehicle_on_paths"])
    );
    assert_eq!(
        result["policySummary"]["sar"]["vehicleOnPathsUnknownWidth"],
        "allow"
    );
    let (status, error) = route(r#"{"relaxations": {"vehicleOnPaths": {"factor": 2}}}"#);
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    let (status, result) = route(r#"{"relaxations": {"wrongWay": {}, "legalAccess": {}}}"#);
    assert_eq!(status, WAYFARER_OK, "{result}");
    assert_eq!(
        result["sar"]["enabled"],
        serde_json::json!(["legal_access", "wrong_way"])
    );
    assert_eq!(result["policySummary"]["sar"]["wrongWayFactor"], 2.0);
    let (status, error) = route(r#"{"relaxations": {"legalAccess": {"factor": 1.0}}}"#);
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    let (status, error) = route(r#"{"relaxations": {"turn_restrictions": {"penalty_s": -1}}}"#);
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    assert_eq!(error["code"], "invalid_request");
    let (status, result) = route(r#"{"relaxations": {"turnRestrictions": {"penaltyS": 30}}}"#);
    assert_eq!(status, WAYFARER_OK, "{result}");
    assert_eq!(
        result["sar"]["enabled"],
        serde_json::json!(["turn_restrictions"])
    );
    assert_eq!(
        result["policySummary"]["sar"]["turnRestrictionPenaltyS"],
        30.0
    );
    assert!(result["qualifiedAccess"].is_array());
    // The workflow reports the same failure.
    let request = CString::new(
        r#"{"locations": [{"point": {"lat": 52.0, "lng": 21.0002}}, {"point": {"lat": 52.0, "lng": 21.0018}}],
            "legs": ["routed"], "profile": "wheeled",
            "options": {"sar": {"relaxations": {"vehicle_on_paths": {"classes": ["steps"]}}}}}"#,
    )
    .unwrap();
    let mut out = ptr::null_mut();
    let status =
        unsafe { wayfarer_route_with_cancel(package, request.as_ptr(), ptr::null(), &mut out) };
    let error = take(out);
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    assert_eq!(error["code"], "invalid_request");
    unsafe { wayfarer_close(package) };
}

/// Every key path in `value` (`a.b`, `a[].c`), arrays merged.
fn key_paths(value: &Value, prefix: &str, out: &mut std::collections::BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                out.insert(path.clone());
                key_paths(child, &path, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                key_paths(item, &format!("{prefix}[]"), out);
            }
        }
        _ => {}
    }
}

/// The JSON keys of every response kind are part of the ABI: renaming or
/// removing one breaks hosts. This pins the keys the fixture requests return
/// (`tests/abi-keys.json`); after an intended change, rerun with
/// `UPDATE_ABI_KEYS=1` and bump `WAYFARER_ABI_VERSION` if a key a host
/// may read was renamed or removed.
#[test]
fn response_keys_are_pinned() {
    let mut responses = Vec::<(&str, Value)>::new();
    responses.push(("versions", take(wayfarer_versions())));
    let path = fixture();
    let mut package = ptr::null_mut();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_open(path.as_ptr(), ptr::null(), &mut package, &mut out) };
    assert_eq!(status, WAYFARER_OK);
    responses.push(("open", take(out)));
    let mut out = ptr::null_mut();
    assert_eq!(
        unsafe { wayfarer_verify(path.as_ptr(), &mut out) },
        WAYFARER_OK
    );
    responses.push(("verify", take(out)));
    for (name, function, request) in CANCELLABLE {
        let (status, value) = call_with_cancel(function, package, request, ptr::null());
        assert_eq!(status, WAYFARER_OK, "{name}: {value}");
        responses.push((name, value));
    }
    let (status, error) = call(
        wayfarer_route,
        package,
        r#"{"locations": [{"point": {"lat": 10.0, "lng": 10.0}}, {"point": {"lat": 52.0, "lng": 21.0018}}], "profile": "wheeled"}"#,
    );
    assert_eq!(status, WAYFARER_ROUTE_ERROR);
    responses.push(("route error", error));
    let far = WORKFLOW.replace("21.0018", "10.0");
    let (status, error) = call_with_cancel(wayfarer_route_with_cancel, package, &far, ptr::null());
    assert_eq!(status, WAYFARER_ROUTE_ERROR);
    responses.push(("workflow error", error));
    let dir = tempfile::tempdir().unwrap();
    let request = json!({
        "path": dir.path().join("network.geojson").to_str().unwrap(),
        "layers": ["edges", "components", "unreachable", "restrictions"],
    })
    .to_string();
    let (status, summary) =
        call_with_cancel(wayfarer_export_network, package, &request, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{summary}");
    responses.push(("export network", summary));
    let (_, route) = call(wayfarer_route, package, ROUTE);
    unsafe { wayfarer_close(package) };
    let (status, prepared, info) = prepare(&serde_json::json!({ "route": route }).to_string());
    assert_eq!(status, WAYFARER_OK, "{info}");
    responses.push(("navigation route", info));
    let (status, first) = progress(
        prepared,
        r#"{"sample": {"position": {"lat": 52.0, "lng": 21.0006}, "sampledAtMs": 1000}}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{first}");
    responses.push(("navigation progress", first));
    unsafe { wayfarer_navigation_route_free(prepared) };

    // `ABI_RESPONSE_DIR=<dir>` writes each response, to check them against
    // `schema/` with an outside validator.
    if let Some(dir) = std::env::var_os("ABI_RESPONSE_DIR") {
        for (name, value) in &responses {
            let path = std::path::Path::new(&dir).join(format!("{}.json", name.replace(' ', "-")));
            std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
        }
    }
    let actual = Value::Object(
        responses
            .into_iter()
            .map(|(name, value)| {
                let mut paths = std::collections::BTreeSet::new();
                key_paths(&value, "", &mut paths);
                (name.to_string(), Value::from_iter(paths))
            })
            .collect(),
    );
    let pinned = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/abi-keys.json");
    if std::env::var_os("UPDATE_ABI_KEYS").is_some() {
        std::fs::write(
            pinned,
            serde_json::to_string_pretty(&actual).unwrap() + "\n",
        )
        .unwrap();
    }
    let expected: Value = serde_json::from_str(
        &std::fs::read_to_string(pinned)
            .expect("tests/abi-keys.json (UPDATE_ABI_KEYS=1 writes it)"),
    )
    .unwrap();
    assert!(
        actual == expected,
        "response keys changed; rerun with UPDATE_ABI_KEYS=1 if intended (see the test's docs)"
    );
}

#[test]
fn points_snap_and_geometry_projects_onto_the_road() {
    let package = open();
    let (status, snapped) = call(
        wayfarer_snap,
        package,
        r#"{"point": {"lat": 52.0001, "lng": 21.001}, "profile": "wheeled"}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{snapped}");
    let candidates = snapped["candidates"].as_array().unwrap();
    assert!(!candidates.is_empty(), "{snapped}");
    let (status, nothing) = call(
        wayfarer_snap,
        package,
        r#"{"point": {"lat": 10.0, "lng": 10.0}, "profile": "wheeled"}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{nothing}");
    assert!(nothing["candidates"].as_array().unwrap().is_empty());

    let (status, projected) = call(
        wayfarer_project,
        package,
        r#"{"geometryKind": "line", "points": [{"lat": 52.0001, "lng": 21.0005}, {"lat": 52.0001, "lng": 21.0012}], "projectionDistanceM": 30}"#,
    );
    assert_eq!(status, WAYFARER_OK, "{projected}");
    assert!(
        !projected["edgeIds"].as_array().unwrap().is_empty(),
        "{projected}"
    );
    let (status, error) = call(
        wayfarer_project,
        package,
        r#"{"geometryKind": "line", "points": [], "projectionDistanceM": 30}"#,
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    unsafe { wayfarer_close(package) };
}

#[test]
fn requests_beyond_the_limits_fail_as_a_whole() {
    let package = open();
    let point = r#"{"lat": 52.0001, "lng": 21.001}"#;
    let side = |count: usize| format!("[{}]", vec![point; count].join(","));
    let cases = [
        (
            wayfarer_matrix as Call,
            format!(
                r#"{{"sources": {}, "targets": {}, "profile": "wheeled"}}"#,
                side(1001),
                side(1000)
            ),
            "request_too_large",
        ),
        (
            wayfarer_matrix,
            format!(
                r#"{{"sources": [{point}], "targets": [{point}], "profile": "wheeled", "options": {{"maxCorrelationDistanceM": 10001}}}}"#
            ),
            "request_too_large",
        ),
        (
            wayfarer_isochrone,
            format!(
                r#"{{"origin": {point}, "profile": "wheeled", "contours": [{{"contour": -1.0, "metric": "time_seconds"}}]}}"#
            ),
            "invalid_request",
        ),
        (
            wayfarer_snap,
            format!(r#"{{"point": {point}, "profile": "wheeled", "maxDistanceM": 10001}}"#),
            "request_too_large",
        ),
        (
            wayfarer_snap,
            format!(r#"{{"point": {point}, "profile": "wheeled", "candidateLimit": 65}}"#),
            "request_too_large",
        ),
        (
            wayfarer_project,
            format!(
                r#"{{"geometryKind": "point", "points": [{point}], "projectionDistanceM": 100001}}"#
            ),
            "request_too_large",
        ),
    ];
    for (function, request, code) in cases {
        let (status, error) = call(function, package, &request);
        assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
        assert_eq!(error["code"], code, "{error}");
    }

    let samples = format!(r#"[{{"position": {point}}}]"#);
    let request = CString::new(format!(
        r#"{{"samples": {samples}, "profile": "wheeled", "options": {{"maxCorrelationDistanceM": 10001}}}}"#
    ))
    .unwrap();
    let mut out = ptr::null_mut();
    let status = unsafe { wayfarer_map_match(package, request.as_ptr(), ptr::null(), &mut out) };
    let error = take(out);
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    assert_eq!(error["code"], "request_too_large", "{error}");
    unsafe { wayfarer_close(package) };
}

type Call = unsafe extern "C" fn(*const WayfarerPackage, *const c_char, *mut *mut c_char) -> i32;

#[test]
fn exports_the_network_to_files() {
    let package = open();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("network.csv");
    let request = json!({
        "path": path.to_str().unwrap(),
        "profiles": ["wheeled"],
    })
    .to_string();
    let (status, summary) =
        call_with_cancel(wayfarer_export_network, package, &request, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{summary}");
    assert_eq!(summary["format"], "csv");
    assert_eq!(summary["layers"][0]["layer"], "edges");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("WKT,edgeId,"));
    assert_eq!(
        text.lines().count() as u64 - 1,
        summary["layers"][0]["featureCount"].as_u64().unwrap()
    );

    let (status, error) = call_with_cancel(
        wayfarer_export_network,
        package,
        r#"{"layers": ["edges"]}"#,
        ptr::null(),
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");

    let cancel = wayfarer_cancel_token_new(0);
    unsafe { wayfarer_cancel_token_cancel(cancel) };
    let cancelled = dir.path().join("cancelled.geojson");
    let request = json!({ "path": cancelled.to_str().unwrap() }).to_string();
    let (status, error) = call_with_cancel(wayfarer_export_network, package, &request, cancel);
    assert_eq!(status, WAYFARER_CANCELLED, "{error}");
    assert!(!cancelled.exists());
    unsafe { wayfarer_cancel_token_free(cancel) };
    unsafe { wayfarer_close(package) };
}

#[test]
fn writes_travel_time_rasters_to_geotiff() {
    let package = open();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("minutes.tif");
    let request = json!({
        "path": path.to_str().unwrap(),
        "facilities": [{"id": 7, "point": {"lat": 52.0, "lng": 21.0002}}],
        "profile": "wheeled",
        "maxTimeS": 600,
        "grid": {"bbox": [20.999, 51.999, 21.003, 52.001], "cellArcSeconds": 1},
        "bands": ["time", "facility"],
    })
    .to_string();
    let (status, summary) =
        call_with_cancel(wayfarer_travel_time_raster, package, &request, ptr::null());
    assert_eq!(status, WAYFARER_OK, "{summary}");
    assert_eq!(summary["output"], path.to_str().unwrap());
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(summary["bytes"].as_u64().unwrap(), bytes.len() as u64);
    assert!(bytes.starts_with(b"II*\0") || bytes.starts_with(b"II+\0"));
    assert!(summary["reachedCells"].as_u64().unwrap() > 0);
    assert_eq!(summary["bands"], json!(["time", "facility"]));
    // No file is left beside it.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    let mut no_path: Value = serde_json::from_str(&request).unwrap();
    no_path.as_object_mut().unwrap().remove("path");
    let (status, error) = call_with_cancel(
        wayfarer_travel_time_raster,
        package,
        &no_path.to_string(),
        ptr::null(),
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT, "{error}");
    assert_eq!(error["message"], "request: path");

    let cancel = wayfarer_cancel_token_new(0);
    unsafe { wayfarer_cancel_token_cancel(cancel) };
    let cancelled = dir.path().join("cancelled.tif");
    let mut request: Value = serde_json::from_str(&request).unwrap();
    request["path"] = json!(cancelled.to_str().unwrap());
    let (status, error) = call_with_cancel(
        wayfarer_travel_time_raster,
        package,
        &request.to_string(),
        cancel,
    );
    assert_eq!(status, WAYFARER_CANCELLED, "{error}");
    assert!(!cancelled.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    unsafe { wayfarer_cancel_token_free(cancel) };
    unsafe { wayfarer_close(package) };
}

/// Every result carries the wire version and the warnings its request drew;
/// a request may name the version, and another version is refused.
#[test]
fn results_carry_the_api_version_and_the_request_warnings() {
    let package = open();
    let (status, route) = call(wayfarer_route, package, ROUTE);
    assert_eq!(status, WAYFARER_OK, "{route}");
    assert_eq!(route["apiVersion"], 1);
    assert_eq!(route["warnings"], json!([]));

    // An alias spelling, a misspelt option and the deprecated profile name,
    // each found at its depth (the route's fields sit beside the workflow's).
    let request = r#"{"apiVersion": 1, "locations": [{"point": {"lat": 52.0, "lng": 21.0002}}, {"point": {"lat": 52.0, "lng": 21.0018}, "options": {"heading_deg": 90}}], "profile": "default", "options": {"max_correlation_distance_m": 30, "maxCorelationDistanceM": 5}, "overlaySets": [], "colour": "red"}"#;
    let (status, route) = call(wayfarer_route, package, request);
    assert_eq!(status, WAYFARER_OK, "{route}");
    let warnings = route["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|warning| {
            (
                warning["code"].as_str().unwrap(),
                warning["path"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        warnings,
        [
            ("unknown_key", "colour"),
            ("alias", "locations[1].options.heading_deg"),
            ("unknown_key", "options.maxCorelationDistanceM"),
            ("alias", "options.max_correlation_distance_m"),
            ("deprecated", "profile"),
        ],
        "{route}"
    );

    // Requests whose top level refuses unknown keys take `apiVersion` too.
    let snap =
        r#"{"apiVersion": 1, "point": {"lat": 52.0001, "lng": 21.001}, "profile": "wheeled"}"#;
    let (status, snapped) = call(wayfarer_snap, package, snap);
    assert_eq!(status, WAYFARER_OK, "{snapped}");
    assert_eq!(snapped["apiVersion"], 1);

    let (status, error) = call(
        wayfarer_matrix,
        package,
        &MATRIX.replacen('{', r#"{"apiVersion": 2, "#, 1),
    );
    assert_eq!(status, WAYFARER_INVALID_ARGUMENT);
    assert_eq!(error["code"], "unsupported_api_version", "{error}");
    assert_eq!(error["apiVersion"], 1);

    // A route passed back for navigation is a result, and results are open.
    let (_, route) = call(wayfarer_route, package, ROUTE);
    unsafe { wayfarer_close(package) };
    let (status, prepared, info) = prepare(&json!({ "route": route }).to_string());
    assert_eq!(status, WAYFARER_OK, "{info}");
    assert_eq!(info["warnings"], json!([]), "{info}");
    let sample = r#"{"sample": {"position": {"lat": 52.0, "lng": 21.0006}, "sampledAtMs": 1000}}"#;
    let (_, first) = progress(prepared, sample);
    let next = json!({
        "sample": {"position": {"lat": 52.0, "lng": 21.0009}, "sampledAtMs": 2000},
        "previous": first,
    });
    let (status, second) = progress(prepared, &next.to_string());
    assert_eq!(status, WAYFARER_OK, "{second}");
    assert_eq!(second["warnings"], json!([]), "{second}");
    unsafe { wayfarer_navigation_route_free(prepared) };

    let versions = take(wayfarer_versions());
    assert_eq!(versions["apiVersion"], 1);
}
