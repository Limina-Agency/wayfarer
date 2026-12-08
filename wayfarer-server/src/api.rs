//! Wayfarer's own JSON API: `POST /v1/{route,matrix,nearest,trip,isochrone,
//! match,snap}` with the request JSON the C ABI and `wayfarer <query>
//! --request` take, answered with the same result JSON, and errors as the
//! C ABI's error object (`{"code", "message"}`, plus `segmentIndex` and
//! `diagnostics` for a failed route leg).
//!
//! Requests are parsed by [`parse_request`] and results written by
//! [`stamp_result`], one function each, so that they can move to a shared
//! wire layer (an API version and warnings on every JSON surface) without
//! touching the endpoints.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wayfarer::{
    MapMatchRequest, NearestRequest, OptimizeTripRequest, PackageQualityStatus, RouteCancellation,
    RouteError, RouteIsochroneRequest, RouteMatrixRequest, RoutingEngine, RoutingPackage,
    SnapRequest,
};
use wayfarer_service::{
    RouteWorkflowError, RouteWorkflowRequest, RouteWorkflowSourceContext, RoutingSourceId,
    compile_route_workflow,
};

/// The most samples one map-match request may carry. The engine checks
/// cancellation only before a match starts, so the server bounds the trace
/// instead of relying on its timeout.
pub const MAX_MATCH_SAMPLES: usize = 10_000;

/// The own API's operations, by their path (`/v1/<name>`).
pub const OPERATIONS: [&str; 7] = [
    "route",
    "matrix",
    "nearest",
    "trip",
    "isochrone",
    "match",
    "snap",
];

/// An error answer: an HTTP status and the error object.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    pub status: u16,
    pub body: Value,
}

impl ApiError {
    pub fn new(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({ "code": code, "message": message.into() }),
        }
    }

    /// The request is malformed (`invalid_argument`, as the C ABI).
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(400, "invalid_argument", message)
    }

    /// The error object's `code`.
    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or_default()
    }

    /// A failed request, with the engine's error code.
    pub fn route(error: &RouteError) -> Self {
        let mut failure = Self::new(
            route_error_status(error),
            error_code(error),
            error.to_string(),
        );
        if let RouteError::SarUnavailable { relaxation } = error {
            failure.body["relaxation"] = json!(relaxation);
        }
        failure
    }

    fn workflow(error: RouteWorkflowError) -> Self {
        match error {
            RouteWorkflowError::InvalidRequest(_) => Self::invalid(error.to_string()),
            RouteWorkflowError::RequestTooLarge(_) => {
                Self::new(400, "request_too_large", error.to_string())
            }
            RouteWorkflowError::OverlaySet(_) => {
                Self::new(400, "invalid_overlay_set", error.to_string())
            }
            RouteWorkflowError::Route(failure) => {
                let mut error = Self::route(&failure.error);
                if let Some(index) = failure.segment_index {
                    error.body["segmentIndex"] = json!(index);
                }
                error.body["diagnostics"] =
                    serde_json::to_value(&failure.diagnostics).unwrap_or(Value::Null);
                error
            }
        }
    }
}

/// The engine's error code for `error`: the C ABI's table.
pub fn error_code(error: &RouteError) -> &'static str {
    match error {
        RouteError::GraphNotReady => "graph_not_ready",
        RouteError::NoCandidate { .. } => "no_candidate",
        RouteError::ImpossibleMobilityProfile { .. } => "impossible_mobility_profile",
        RouteError::Disconnected => "disconnected",
        RouteError::BlockedCorridor { .. } => "blocked_corridor",
        RouteError::NoPath { .. } => "no_path",
        RouteError::SearchBudgetExceeded { .. } => "search_budget_exceeded",
        RouteError::MissingEdgeMetadata { .. } => "missing_edge_metadata",
        RouteError::Cancelled {
            deadline_exceeded: false,
        } => "cancelled",
        RouteError::Cancelled {
            deadline_exceeded: true,
        } => "deadline_exceeded",
        RouteError::SarUnavailable { .. } => "sar_unavailable",
        RouteError::InvalidRequest { .. } => "invalid_request",
        RouteError::RequestTooLarge { .. } => "request_too_large",
        RouteError::NoMatch => "no_match",
    }
}

/// The HTTP status of a failed request: 400 for a request the engine
/// refuses, 503 when it was stopped (its timeout, or the server shutting
/// down), 500 for a package that cannot answer, and 422 for a valid request
/// with no answer (no road nearby, no path, no match).
pub fn route_error_status(error: &RouteError) -> u16 {
    match error {
        RouteError::InvalidRequest { .. } | RouteError::RequestTooLarge { .. } => 400,
        RouteError::Cancelled { .. } => 503,
        RouteError::GraphNotReady | RouteError::MissingEdgeMetadata { .. } => 500,
        RouteError::NoCandidate { .. }
        | RouteError::ImpossibleMobilityProfile { .. }
        | RouteError::Disconnected
        | RouteError::BlockedCorridor { .. }
        | RouteError::NoPath { .. }
        | RouteError::SearchBudgetExceeded { .. }
        | RouteError::SarUnavailable { .. }
        | RouteError::NoMatch => 422,
    }
}

/// A warning about a request that was still answered: the shape of the
/// shared wire layer's warning (`{"code", "path", "message"}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Warning {
    pub code: String,
    /// Where in the request (`locations[1].options`); empty for the request
    /// itself.
    pub path: String,
    pub message: String,
}

/// A parsed request and the warnings parsing raised.
#[derive(Debug)]
pub struct Parsed<T> {
    pub request: T,
    pub warnings: Vec<Warning>,
}

/// Parses a request body: JSON as the C ABI takes it. The one place request
/// JSON is read; the shared wire layer (`wayfarer::wire::from_str`, which
/// warns about unknown keys and accepts `apiVersion`) replaces its body.
pub fn parse_request<T: DeserializeOwned>(body: &[u8]) -> Result<Parsed<T>, ApiError> {
    let request = serde_json::from_slice(body)
        .map_err(|error| ApiError::invalid(format!("request: {error}")))?;
    Ok(Parsed {
        request,
        warnings: Vec::new(),
    })
}

/// Writes a result as the response body: the result's own JSON, as the CLI
/// prints it (compact), with the parse warnings as `warnings` when there are
/// any. The one place results are written; the shared wire layer
/// (`wayfarer::wire::stamped`, which adds `apiVersion` and always
/// `warnings`) replaces its body.
pub fn stamp_result<T: Serialize>(result: &T, warnings: &[Warning]) -> Result<Vec<u8>, ApiError> {
    let internal = |error: serde_json::Error| ApiError::new(500, "internal", error.to_string());
    if warnings.is_empty() {
        return serde_json::to_vec(result).map_err(internal);
    }
    let mut value = serde_json::to_value(result).map_err(internal)?;
    if let Value::Object(object) = &mut value {
        object.insert(
            "warnings".into(),
            serde_json::to_value(warnings).map_err(internal)?,
        );
    }
    serde_json::to_vec(&value).map_err(internal)
}

/// Answers operation `operation` (one of [`OPERATIONS`]) with request
/// `body` on `engine`; `cancellation` stops it (the server's timeout and
/// shutdown).
pub fn handle(
    engine: &RoutingEngine,
    operation: &str,
    body: &[u8],
    cancellation: RouteCancellation,
) -> Result<Vec<u8>, ApiError> {
    match operation {
        "route" => {
            let Parsed {
                mut request,
                warnings,
            } = parse_request::<RouteWorkflowRequest>(body)?;
            request.route.options.cancellation = cancellation;
            let package = engine.package();
            let source = RouteWorkflowSourceContext {
                source_id: RoutingSourceId::new(package.graph_id())
                    .or_else(|_| RoutingSourceId::new("package"))
                    .map_err(|error| ApiError::new(500, "internal", error.to_string()))?,
                revision: package.dataset_hash().to_string(),
                cache_hit: false,
            };
            let result =
                compile_route_workflow(engine, source, request).map_err(ApiError::workflow)?;
            stamp_result(&result, &warnings)
        }
        "matrix" => {
            let Parsed {
                mut request,
                warnings,
            } = parse_request::<RouteMatrixRequest>(body)?;
            request
                .validate()
                .map_err(|error| ApiError::route(&error))?;
            request.options.cancellation = cancellation;
            let matrix = engine.matrix(request);
            // A cancelled matrix fails every searchable cell alike: one error,
            // as the C ABI.
            for cell in &matrix.cells {
                let deadline_exceeded = match cell.failure_reason.as_deref() {
                    Some("cancelled") => false,
                    Some("deadline_exceeded") => true,
                    _ => continue,
                };
                return Err(ApiError::route(&RouteError::Cancelled {
                    deadline_exceeded,
                }));
            }
            stamp_result(&matrix, &warnings)
        }
        "nearest" => {
            let Parsed {
                mut request,
                warnings,
            } = parse_request::<NearestRequest>(body)?;
            request.options.cancellation = cancellation;
            let result = engine
                .nearest(request)
                .map_err(|error| ApiError::route(&error))?;
            stamp_result(&result, &warnings)
        }
        "trip" => {
            let Parsed {
                mut request,
                warnings,
            } = parse_request::<OptimizeTripRequest>(body)?;
            request.options.cancellation = cancellation;
            let result = engine
                .optimize_trip(request)
                .map_err(|error| ApiError::route(&error))?;
            stamp_result(&result, &warnings)
        }
        "isochrone" => {
            let Parsed {
                mut request,
                warnings,
            } = parse_request::<RouteIsochroneRequest>(body)?;
            request.options.cancellation = cancellation;
            let result = engine
                .isochrone(request)
                .map_err(|error| ApiError::route(&error))?;
            stamp_result(&result, &warnings)
        }
        "match" => {
            let Parsed {
                mut request,
                warnings,
            } = parse_request::<MapMatchRequest>(body)?;
            if request.samples.len() > MAX_MATCH_SAMPLES {
                return Err(ApiError::route(&RouteError::RequestTooLarge {
                    what: "trace samples",
                }));
            }
            request.cancellation = cancellation;
            let result = engine
                .map_match(request)
                .map_err(|error| ApiError::route(&error))?;
            stamp_result(&result, &warnings)
        }
        "snap" => {
            let Parsed { request, warnings } = parse_request::<SnapRequest>(body)?;
            request
                .validate()
                .map_err(|error| ApiError::route(&error))?;
            stamp_result(&engine.snap(request), &warnings)
        }
        _ => Err(ApiError::new(
            404,
            "not_found",
            format!("no operation `{operation}`"),
        )),
    }
}

/// What `GET /v1/info` reports of a package: the C ABI's `wayfarer_info`.
pub fn package_info(package: &RoutingPackage) -> Value {
    let metadata = package.metadata();
    let counts = package.counts();
    json!({
        "formatVersion": package.format_version(),
        "costingModelVersion": metadata.costing_model_version,
        "graphId": metadata.graph_id,
        "countryCode": metadata.country_code,
        "datasetHash": package.dataset_hash(),
        "contentHash": package.content_hash(),
        "byteLen": package.byte_len(),
        "nodeCount": counts.node_count,
        "edgeCount": counts.edge_count,
        "memoryProfile": package.memory_profile(),
        "validation": package.validation(),
        "memory": package.memory_stats(),
        "quality": {
            "status": metadata.quality.status,
            "reasons": metadata.quality.reasons,
            "ready": metadata.quality.status != PackageQualityStatus::Stale,
        },
        "sarCapability": package.sar_capability(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_carry_the_engine_code_and_a_status() {
        let error = ApiError::route(&RouteError::NoCandidate { endpoint: "origin" });
        assert_eq!((error.status, error.code()), (422, "no_candidate"));
        let error = ApiError::route(&RouteError::Cancelled {
            deadline_exceeded: true,
        });
        assert_eq!((error.status, error.code()), (503, "deadline_exceeded"));
        let error = ApiError::route(&RouteError::RequestTooLarge { what: "cells" });
        assert_eq!((error.status, error.code()), (400, "request_too_large"));
    }

    #[test]
    fn requests_parse_as_the_c_abi_takes_them() {
        let parsed: Parsed<SnapRequest> = parse_request(
            br#"{"point": {"lat": 43.7, "lng": 7.4}, "profile": "on_foot", "maxDistanceM": 50}"#,
        )
        .unwrap();
        assert_eq!(parsed.request.max_distance_m, Some(50));
        assert!(parsed.warnings.is_empty());
        let error = parse_request::<SnapRequest>(br#"{"point": 1}"#).unwrap_err();
        assert_eq!((error.status, error.code()), (400, "invalid_argument"));
        assert_eq!(stamp_result(&json!({"a": 1}), &[]).unwrap(), br#"{"a":1}"#);
        let warning = Warning {
            code: "unknown_key".into(),
            path: "extra".into(),
            message: "ignored".into(),
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&stamp_result(&json!({"a": 1}), &[warning]).unwrap())
                .unwrap(),
            json!({"a": 1, "warnings": [{"code": "unknown_key", "path": "extra", "message": "ignored"}]})
        );
    }
}
