//! `Engine`: an open routing package and the requests it answers.

use std::sync::Arc;
use std::time::Duration;

use js_sys::Uint8Array;
use serde::Deserialize;
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use wayfarer::{
    MapMatchRequest, NearestRequest, OptimizeTripRequest, PackageBytes, PackageQualityStatus,
    PackageSource, PackageValidation, ProjectRequest, RouteAreaIsochroneRequest, RouteCancellation,
    RouteError, RouteIsochroneRequest, RouteMatrixRequest, RoutePackageMemoryProfile,
    RoutingEngine, RoutingPackage, SnapRequest, limits,
};
use wayfarer_service::{
    RouteWorkflowRequest, RouteWorkflowSourceContext, RoutingSourceId, compile_route_workflow,
};

use crate::error::Failure;
use crate::wire::{parse_options, parse_request, respond};

// The request and result types, generated from `schema/` (types/generate.py),
// and the shapes of this module's own options and info.
#[wasm_bindgen(typescript_custom_section)]
const SCHEMA_TYPES: &str = include_str!("../types/schema.d.ts");

#[wasm_bindgen(typescript_custom_section)]
const ENGINE_TYPES: &str = r#"
/** Options of `Engine.fromBytes`. */
export interface EngineOptions {
  /**
   * How much memory the package keeps between requests: `"mobile"` (the
   * default here) bounds it by `memoryBudgetBytes` (64 MiB unless set);
   * `"desktop"` keeps more and is unbounded. Results are the same.
   */
  memoryProfile?: "desktop" | "mobile";
  /** The dirty memory kept between requests at most, in bytes. */
  memoryBudgetBytes?: number | null;
}

/** Options of a request that can run long. */
export interface CallOptions {
  /**
   * Stop the request this many milliseconds from now, failing with code
   * `deadline_exceeded` (a matrix too: not as failed cells).
   */
  timeoutMs?: number | null;
}

/** An open package, as the C ABI's `wayfarer_info` reports it. */
export interface PackageInfo {
  formatVersion: number;
  costingModelVersion: number;
  graphId: string;
  countryCode: string | null;
  datasetHash: string;
  contentHash: string;
  byteLen: number;
  nodeCount: number;
  edgeCount: number;
  memoryProfile: "desktop" | "mobile";
  validation: "full" | "trusted";
  memory: Record<string, unknown>;
  quality: { status: "ready" | "warning" | "stale"; reasons: string[]; ready: boolean };
  sarCapability: Record<string, unknown>;
}

/** The module's versions. */
export interface Versions {
  library: string;
  readableFormats: [number, number];
  costingModel: number;
}

/**
 * What every call throws on failure: `code` is the engine's error code
 * (`invalid_argument`, `invalid_request`, `request_too_large`,
 * `invalid_package`, `no_candidate`, `no_path`, `disconnected`,
 * `deadline_exceeded`, ...). A failed route leg adds `segmentIndex` and
 * the search's `diagnostics`.
 */
export interface WayfarerError extends Error {
  name: "WayfarerError";
  code: string;
  segmentIndex?: number;
  diagnostics?: unknown;
  relaxation?: unknown;
}
"#;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct EngineOptions {
    memory_profile: RoutePackageMemoryProfile,
    memory_budget_bytes: Option<f64>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            // A page's memory only grows (wasm memory is never returned),
            // so keep what the mobile profile keeps.
            memory_profile: RoutePackageMemoryProfile::Mobile,
            memory_budget_bytes: None,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct CallOptions {
    timeout_ms: Option<f64>,
}

impl CallOptions {
    fn cancellation(options: Option<JsValue>) -> Result<RouteCancellation, Failure> {
        let options: Self = parse_options(options)?;
        let cancellation = RouteCancellation::default();
        Ok(match options.timeout_ms {
            None => cancellation,
            Some(ms) if ms.is_finite() && ms >= 0.0 => {
                cancellation.with_timeout(Duration::from_secs_f64(ms / 1e3))
            }
            Some(_) => {
                return Err(Failure::invalid(
                    "options: timeoutMs is not a non-negative number",
                ));
            }
        })
    }
}

/// An open routing package. Every call is synchronous: run it in a worker
/// to keep a page responsive during long matrices or isochrones.
#[wasm_bindgen]
pub struct Engine {
    engine: RoutingEngine,
}

#[wasm_bindgen]
impl Engine {
    /// Opens the package in `bytes` (a whole `.mrt` file) with every check
    /// of a file open. The bytes are copied once into the module's memory;
    /// the array can be dropped afterwards.
    #[wasm_bindgen(js_name = fromBytes)]
    pub fn from_bytes(
        bytes: &Uint8Array,
        #[wasm_bindgen(unchecked_optional_param_type = "EngineOptions")] options: Option<JsValue>,
    ) -> Result<Engine, JsValue> {
        crate::host::install();
        let options: EngineOptions = parse_options(options)?;
        let mut buffer = PackageBytes::zeroed(bytes.length() as usize);
        bytes.copy_to(buffer.as_mut_slice());
        let package = RoutingPackage::open_source(
            PackageSource::Bytes(buffer),
            options.memory_profile,
            &PackageValidation::Full,
        )
        .map_err(Failure::package)?;
        if let Some(budget) = options.memory_budget_bytes {
            if !(budget.is_finite() && budget >= 0.0) {
                return Err(Failure::invalid(
                    "options: memoryBudgetBytes is not a non-negative number",
                )
                .into());
            }
            package.set_memory_budget(Some(budget as usize));
        }
        Ok(Self {
            engine: RoutingEngine::from_package(Arc::new(package)),
        })
    }

    /// The module's version, the package formats it reads and its costing
    /// model.
    #[wasm_bindgen(unchecked_return_type = "Versions")]
    pub fn versions() -> Result<JsValue, JsValue> {
        respond(Ok(json!({
            "library": env!("CARGO_PKG_VERSION"),
            "readableFormats": [
                wayfarer_package::format::MIN_READ_FORMAT_VERSION,
                wayfarer::ROUTING_PACKAGE_FORMAT_VERSION,
            ],
            "costingModel": wayfarer_costing::COSTING_MODEL_VERSION,
        })))
    }

    /// The package's format and costing versions, counts, hashes, memory
    /// and quality, as the C ABI's `wayfarer_info`.
    #[wasm_bindgen(unchecked_return_type = "PackageInfo")]
    pub fn info(&self) -> Result<JsValue, JsValue> {
        respond(Ok(package_info(self.engine.package())))
    }

    /// A route through two or more locations, with overlays and overlay
    /// sets: the C ABI's `wayfarer_route` and `wayfarer route --request`.
    #[wasm_bindgen(unchecked_return_type = "RouteWorkflowResult")]
    pub fn route(
        &self,
        #[wasm_bindgen(unchecked_param_type = "RouteWorkflowRequest | string")] request: JsValue,
        #[wasm_bindgen(unchecked_optional_param_type = "CallOptions")] options: Option<JsValue>,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let mut request: RouteWorkflowRequest = parse_request(&request)?;
            request.route.options.cancellation = CallOptions::cancellation(options)?;
            let package = self.engine.package();
            let source = RouteWorkflowSourceContext {
                source_id: RoutingSourceId::new(package.graph_id())
                    .or_else(|_| RoutingSourceId::new("package"))
                    .map_err(|error| Failure::internal(error.to_string()))?,
                revision: package.dataset_hash().to_string(),
                cache_hit: false,
            };
            compile_route_workflow(&self.engine, source, request).map_err(Failure::workflow)
        })())
    }

    /// The cost, time and distance between every source and target.
    /// Unreachable cells are reported per cell; a cancelled matrix throws.
    #[wasm_bindgen(unchecked_return_type = "RouteMatrixResult")]
    pub fn matrix(
        &self,
        #[wasm_bindgen(unchecked_param_type = "RouteMatrixRequest | string")] request: JsValue,
        #[wasm_bindgen(unchecked_optional_param_type = "CallOptions")] options: Option<JsValue>,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let mut request: RouteMatrixRequest = parse_request(&request)?;
            request.validate().map_err(|error| Failure::route(&error))?;
            request.options.cancellation = CallOptions::cancellation(options)?;
            let matrix = self.engine.matrix(request);
            // A cancelled matrix fails every searchable cell alike.
            for cell in &matrix.cells {
                let deadline_exceeded = match cell.failure_reason.as_deref() {
                    Some("cancelled") => false,
                    Some("deadline_exceeded") => true,
                    _ => continue,
                };
                return Err(Failure::route(&RouteError::Cancelled { deadline_exceeded }));
            }
            Ok(matrix)
        })())
    }

    /// The `k` targets cheapest to travel to from the source (or from which
    /// to travel to it), cheapest first.
    #[wasm_bindgen(unchecked_return_type = "NearestResult")]
    pub fn nearest(
        &self,
        #[wasm_bindgen(unchecked_param_type = "NearestRequest | string")] request: JsValue,
        #[wasm_bindgen(unchecked_optional_param_type = "CallOptions")] options: Option<JsValue>,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let mut request: NearestRequest = parse_request(&request)?;
            request.options.cancellation = CallOptions::cancellation(options)?;
            self.engine
                .nearest(request)
                .map_err(|error| Failure::route(&error))
        })())
    }

    /// The cheapest order to visit the stops in, with each leg's cell: the
    /// C ABI's `wayfarer_optimize_trip`.
    #[wasm_bindgen(unchecked_return_type = "OptimizeTripResult")]
    pub fn trip(
        &self,
        #[wasm_bindgen(unchecked_param_type = "OptimizeTripRequest | string")] request: JsValue,
        #[wasm_bindgen(unchecked_optional_param_type = "CallOptions")] options: Option<JsValue>,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let mut request: OptimizeTripRequest = parse_request(&request)?;
            request.options.cancellation = CallOptions::cancellation(options)?;
            self.engine
                .optimize_trip(request)
                .map_err(|error| Failure::route(&error))
        })())
    }

    /// Isochrone contours (by time or distance) around an origin, as
    /// polygons or lines.
    #[wasm_bindgen(unchecked_return_type = "RouteIsochroneResult")]
    pub fn isochrone(
        &self,
        #[wasm_bindgen(unchecked_param_type = "RouteIsochroneRequest | string")] request: JsValue,
        #[wasm_bindgen(unchecked_optional_param_type = "CallOptions")] options: Option<JsValue>,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let mut request: RouteIsochroneRequest = parse_request(&request)?;
            request.options.cancellation = CallOptions::cancellation(options)?;
            self.engine
                .isochrone(request)
                .map_err(|error| Failure::route(&error))
        })())
    }

    /// An isochrone whose origin is a polygon.
    #[wasm_bindgen(js_name = areaIsochrone, unchecked_return_type = "RouteAreaIsochroneResult")]
    pub fn area_isochrone(
        &self,
        #[wasm_bindgen(unchecked_param_type = "RouteAreaIsochroneRequest | string")]
        request: JsValue,
        #[wasm_bindgen(unchecked_optional_param_type = "CallOptions")] options: Option<JsValue>,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let mut request: RouteAreaIsochroneRequest = parse_request(&request)?;
            request.options.cancellation = CallOptions::cancellation(options)?;
            self.engine
                .area_isochrone(request)
                .map_err(|error| Failure::route(&error))
        })())
    }

    /// The roads near a point its profile may use, best candidate first (no
    /// candidate is an empty result, not an error).
    #[wasm_bindgen(unchecked_return_type = "SnapResult")]
    pub fn snap(
        &self,
        #[wasm_bindgen(unchecked_param_type = "SnapRequest | string")] request: JsValue,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let request: SnapRequest = parse_request(&request)?;
            request.validate().map_err(|error| Failure::route(&error))?;
            Ok(self.engine.snap(request))
        })())
    }

    /// Matches a trace of position samples to the road network.
    #[wasm_bindgen(js_name = "match", unchecked_return_type = "MapMatchResult")]
    pub fn map_match(
        &self,
        #[wasm_bindgen(unchecked_param_type = "MapMatchRequest | string")] request: JsValue,
        #[wasm_bindgen(unchecked_optional_param_type = "CallOptions")] options: Option<JsValue>,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let mut request: MapMatchRequest = parse_request(&request)?;
            if request.samples.is_empty() {
                return Err(Failure::invalid("request: samples is empty"));
            }
            request.cancellation = CallOptions::cancellation(options)?;
            self.engine
                .map_match(request)
                .map_err(|error| Failure::route(&error))
        })())
    }

    /// Projects a point, line or polygon onto the package's edges, as a
    /// route overlay with that geometry would be.
    #[wasm_bindgen(unchecked_return_type = "RouteOverlayGeometryProjection")]
    pub fn project(
        &self,
        #[wasm_bindgen(unchecked_param_type = "ProjectRequest | string")] request: JsValue,
    ) -> Result<JsValue, JsValue> {
        respond((|| {
            let request: ProjectRequest = parse_request(&request)?;
            if request.points.is_empty() || request.points.len() > limits::MAX_ROUTE_OVERLAY_POINTS
            {
                return Err(Failure::invalid("request: points"));
            }
            request.validate().map_err(|error| Failure::route(&error))?;
            Ok(self.engine.project(&request))
        })())
    }
}

/// The C ABI's package info.
fn package_info(package: &RoutingPackage) -> Value {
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
