//! The JSON Schemas of the C ABI's requests and results, in `schema/` at the
//! repository root, generated from the engine's types. After an intended
//! change to a type, rerun with `UPDATE_SCHEMA=1`.
//!
//! Requests the C ABI reads whole may send `apiVersion`; every result carries
//! `apiVersion` and `warnings` (`wayfarer::wire`), so their schemas say so.

use std::path::Path;

use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema};
use serde_json::{Map, Value, json};
use wayfarer::network::{NetworkExportFileRequest, NetworkExportSummary};
use wayfarer::raster::{TravelTimeRasterRequest, TravelTimeRasterSummary};
use wayfarer::wire;
use wayfarer::{
    MapMatchRequest, MapMatchResult, NavigationPositionSample, NearestRequest, NearestResult,
    OptimizeTripRequest, OptimizeTripResult, ProjectRequest, RouteAreaIsochroneRequest,
    RouteAreaIsochroneResult, RouteIsochroneRequest, RouteIsochroneResult, RouteMatrixRequest,
    RouteMatrixResult, RouteNavigationInput, RouteNavigationProgress,
    RouteNavigationProgressOptions, RouteOverlayGeometryProjection, SnapRequest, SnapResult,
    TrafficSpeeds,
};
use wayfarer_compiler::{CompileProgress, CompileRequest, CompileResult};
use wayfarer_sar::{
    CoverageRequest, CoverageResult, ReachRequest, ReachResult, TeamPlanRequest, TeamPlanResult,
};
use wayfarer_service::overlay_set::RouteOverlaySet;
use wayfarer_service::{
    CriticalityWorkflowRequest, CriticalityWorkflowResult, RouteWorkflowRequest,
    RouteWorkflowResult, ScenarioWorkflowRequest, ScenarioWorkflowResult,
};

/// The schema of a part of a request, without the envelope.
fn part<T: JsonSchema>() -> Schema {
    SchemaSettings::draft2020_12()
        .for_deserialize()
        .into_generator()
        .into_root_schema_for::<T>()
}

/// The schema of a whole request: `T`'s, which may also send `apiVersion`.
fn request<T: JsonSchema>() -> Schema {
    let mut schema = part::<T>();
    properties(&mut schema).insert(
        wire::API_VERSION_KEY.to_owned(),
        api_version("The wire version the request is written for; any other value fails with `unsupported_api_version`."),
    );
    schema
}

/// The schema of a result: `T`'s, with `apiVersion` and `warnings` in front.
fn result<T: JsonSchema>() -> Schema {
    let mut schema = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<T>();
    let object = schema.ensure_object();
    let mut properties = Map::new();
    properties.insert(
        wire::API_VERSION_KEY.to_owned(),
        api_version("The wire version of the result."),
    );
    properties.insert(
        "warnings".to_owned(),
        json!({
            "description": "What the request sent that was ignored, misspelled or deprecated.",
            "type": "array",
            "items": {"$ref": "#/$defs/Warning"},
        }),
    );
    let Some(Value::Object(own)) = object.remove("properties") else {
        panic!("a result schema has properties");
    };
    for key in properties.keys() {
        // `wire::stamped` writes these in front of the result's own keys: a
        // result with a key of the same name would send it twice.
        assert!(
            !own.contains_key(key),
            "a result type has its own `{key}`, which the envelope also writes"
        );
    }
    properties.extend(own);
    object.insert("properties".to_owned(), Value::Object(properties));
    let mut required = vec![json!(wire::API_VERSION_KEY), json!("warnings")];
    if let Some(Value::Array(own)) = object.remove("required") {
        required.extend(own);
    }
    object.insert("required".to_owned(), Value::Array(required));

    let mut generator = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator();
    generator.subschema_for::<wire::Warning>();
    let defs = object
        .entry("$defs")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .unwrap();
    for (name, definition) in generator.take_definitions(true) {
        assert!(
            defs.insert(name.clone(), definition).is_none(),
            "a result type has its own `{name}`"
        );
    }
    defs.sort_keys();
    schema
}

fn properties(schema: &mut Schema) -> &mut Map<String, Value> {
    schema
        .ensure_object()
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .expect("a request schema has properties")
}

fn api_version(description: &str) -> Value {
    json!({
        "description": description,
        "type": "integer",
        "const": wire::API_VERSION,
    })
}

#[test]
fn schemas_match_the_types() {
    let schemas = [
        ("route-request", request::<RouteWorkflowRequest>()),
        ("route-result", result::<RouteWorkflowResult>()),
        ("matrix-request", request::<RouteMatrixRequest>()),
        ("matrix-result", result::<RouteMatrixResult>()),
        ("isochrone-request", request::<RouteIsochroneRequest>()),
        ("isochrone-result", result::<RouteIsochroneResult>()),
        (
            "area-isochrone-request",
            request::<RouteAreaIsochroneRequest>(),
        ),
        (
            "area-isochrone-result",
            result::<RouteAreaIsochroneResult>(),
        ),
        (
            "travel-time-raster-request",
            request::<TravelTimeRasterRequest>(),
        ),
        (
            "travel-time-raster-summary",
            result::<TravelTimeRasterSummary>(),
        ),
        ("map-match-request", request::<MapMatchRequest>()),
        ("map-match-result", result::<MapMatchResult>()),
        ("nearest-request", request::<NearestRequest>()),
        ("nearest-result", result::<NearestResult>()),
        ("optimize-trip-request", request::<OptimizeTripRequest>()),
        ("optimize-trip-result", result::<OptimizeTripResult>()),
        ("snap-request", request::<SnapRequest>()),
        ("snap-result", result::<SnapResult>()),
        ("project-request", request::<ProjectRequest>()),
        ("project-result", result::<RouteOverlayGeometryProjection>()),
        ("navigation-input", part::<RouteNavigationInput>()),
        ("navigation-sample", part::<NavigationPositionSample>()),
        (
            "navigation-progress-options",
            part::<RouteNavigationProgressOptions>(),
        ),
        ("navigation-progress", result::<RouteNavigationProgress>()),
        ("overlay-set", part::<RouteOverlaySet>()),
        ("scenario-request", request::<ScenarioWorkflowRequest>()),
        ("scenario-result", result::<ScenarioWorkflowResult>()),
        (
            "criticality-request",
            request::<CriticalityWorkflowRequest>(),
        ),
        ("criticality-result", result::<CriticalityWorkflowResult>()),
        ("traffic-speeds", part::<TrafficSpeeds>()),
        (
            "network-export-request",
            request::<NetworkExportFileRequest>(),
        ),
        ("network-export-result", result::<NetworkExportSummary>()),
        ("compile-request", request::<CompileRequest>()),
        ("compile-progress", result::<CompileProgress>()),
        ("compile-result", result::<CompileResult>()),
        ("sar-reach-request", request::<ReachRequest>()),
        ("sar-reach-result", result::<ReachResult>()),
        ("sar-teams-request", request::<TeamPlanRequest>()),
        ("sar-teams-result", result::<TeamPlanResult>()),
        ("sar-coverage-request", request::<CoverageRequest>()),
        ("sar-coverage-result", result::<CoverageResult>()),
    ];
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../schema");
    let update = std::env::var_os("UPDATE_SCHEMA").is_some();
    let mut stale = Vec::new();
    for (name, schema) in schemas {
        let path = dir.join(format!("{name}.json"));
        let text = serde_json::to_string_pretty(&schema).unwrap() + "\n";
        if update {
            std::fs::write(&path, &text).unwrap();
        } else if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            stale.push(name);
        }
    }
    assert!(
        stale.is_empty(),
        "schema/ is out of date for {stale:?}; rerun with UPDATE_SCHEMA=1 if the change is intended"
    );
}
