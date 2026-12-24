//! The native module of the Python package (`wayfarer._wayfarer`): the engine,
//! the compiler, hazard scenarios and criticality scans, travel-time rasters,
//! network export, traffic speeds, search and rescue planning, the pace model
//! and the terrain compiler, bound directly to the Rust crates. Requests are
//! the JSON shapes of the C ABI and the CLI's `--request` files (`schema/`),
//! passed as Python dicts (or JSON text) and returned as dicts. The Python layer (`python/wayfarer/`) adds keyword
//! forms, the exception classes and the GeoPandas and DuckDB helpers.
//!
//! Every search runs with the GIL released, so an `Engine` serves several
//! Python threads at once. A request takes a timeout in seconds and a
//! `CancelToken`; on the main thread, Ctrl-C (KeyboardInterrupt) cancels it
//! too.

mod pace;
mod raster;
mod terrain;
mod traffic;

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wayfarer::network::{
    NetworkExportError, NetworkExportFileRequest, NetworkExportFormat, NetworkExportRequest,
};
use wayfarer::raster::TravelTimeRasterRequest;
use wayfarer::wire::{self, Warning, WireError};
use wayfarer::{
    GeoPoint, MapMatchRequest, MobilityProfile, NearestRequest, OptimizeTripRequest,
    PackageQualityStatus, PackageValidation, ProjectRequest, RouteAreaIsochroneRequest,
    RouteCancellation, RouteError, RouteIsochroneRequest, RouteMatrixRequest,
    RoutePackageMemoryProfile, RoutingEngine, RoutingPackage, RoutingPackageError, ScenarioBase,
    SnapRequest, limits,
};
use wayfarer_compiler::{CompileError, CompileJob, CompileRequest};
use wayfarer_service::{
    CriticalityWorkflowRequest, HazardError, RouteWorkflowError, RouteWorkflowRequest,
    RouteWorkflowSourceContext, RoutingSourceId, ScenarioWorkflowRequest, compile_route_workflow,
};

// The extension's Rust allocations on mimalloc, as the C library's: the
// engine makes many small, short-lived allocations per request. Python's own
// objects keep Python's allocator.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The thread that imported the module: the one Python delivers signals
/// (Ctrl-C) to, in practice the main thread.
static SIGNAL_THREAD: OnceLock<ThreadId> = OnceLock::new();

/// How often a request waiting on its worker checks for Ctrl-C and its
/// `CancelToken`.
const POLL: Duration = Duration::from_millis(50);

/// The stack of the thread a watched request runs on.
const WORKER_STACK_BYTES: usize = 8 << 20;

// ---------------------------------------------------------------------------
// Errors

/// Which Python exception a failure raises (`wayfarer.errors`); the C
/// library's status codes, one class each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    InvalidRequest,
    Package,
    Route,
    Cancelled,
    Compile,
    Internal,
}

/// A failed call: its kind and the error object the C library would return
/// (`{"code", "message", ...}`, with `diagnostics`, `segmentIndex` or
/// `relaxation` where the engine gives them).
#[derive(Debug)]
struct Failure {
    kind: Kind,
    error: Value,
}

impl Failure {
    fn new(kind: Kind, code: &str, message: impl Into<String>) -> Self {
        Self {
            kind,
            error: json!({ "code": code, "message": message.into() }),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(Kind::InvalidRequest, "invalid_argument", message)
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(Kind::Internal, "internal", message)
    }

    fn package(error: RoutingPackageError) -> Self {
        let code = if error.is_missing() {
            "not_found"
        } else {
            match error {
                RoutingPackageError::Io(_) => "io",
                RoutingPackageError::Invalid(_) => "invalid_package",
                RoutingPackageError::Outdated(_) => "outdated_package",
                RoutingPackageError::TooNew(_) => "package_too_new",
                RoutingPackageError::Unsupported(_) => "unsupported",
            }
        };
        Self::new(Kind::Package, code, error.to_string())
    }

    fn route(error: &RouteError) -> Self {
        let kind = if error.is_cancelled() {
            Kind::Cancelled
        } else if error.is_invalid_request() {
            Kind::InvalidRequest
        } else {
            Kind::Route
        };
        let mut failure = Self::new(kind, route_error_code(error), error.to_string());
        if let RouteError::SarUnavailable { relaxation } = error {
            failure.error["relaxation"] = json!(relaxation);
        }
        failure
    }

    fn workflow(error: RouteWorkflowError) -> Self {
        match error {
            RouteWorkflowError::InvalidRequest(_) => Self::invalid(error.to_string()),
            RouteWorkflowError::RequestTooLarge(_) => {
                Self::new(Kind::InvalidRequest, "request_too_large", error.to_string())
            }
            RouteWorkflowError::OverlaySet(_) => Self::new(
                Kind::InvalidRequest,
                "invalid_overlay_set",
                error.to_string(),
            ),
            RouteWorkflowError::Route(failure) => {
                let mut error = Self::route(&failure.error);
                if let Some(index) = failure.segment_index {
                    error.error["segmentIndex"] = json!(index);
                }
                error.error["diagnostics"] =
                    serde_json::to_value(&failure.diagnostics).unwrap_or(Value::Null);
                error
            }
        }
    }

    /// A scenario's or criticality scan's failure, with the codes the C
    /// library gives it.
    fn hazard(error: HazardError) -> Self {
        match error {
            HazardError::RequestTooLarge(_) => {
                Self::new(Kind::InvalidRequest, "request_too_large", error.to_string())
            }
            HazardError::OverlaySet(_) => Self::new(
                Kind::InvalidRequest,
                "invalid_overlay_set",
                error.to_string(),
            ),
            HazardError::Route(error) => Self::route(&error),
        }
    }

    fn compile(error: &CompileError) -> Self {
        let kind = match error {
            CompileError::InvalidRequest(_) => Kind::InvalidRequest,
            CompileError::Cancelled => Kind::Cancelled,
            CompileError::Failed(_) => Kind::Compile,
        };
        Self::new(kind, error.code(), error.to_string())
    }

    #[cfg(feature = "sar")]
    fn sar(error: &wayfarer_sar::SarError) -> Self {
        match error {
            wayfarer_sar::SarError::InvalidRequest { .. } => {
                Self::new(Kind::InvalidRequest, "invalid_request", error.to_string())
            }
            wayfarer_sar::SarError::Route(route) => Self::route(route),
            _ => Self::internal(error.to_string()),
        }
    }

    /// A network export's failure: the request's, or `io` for a file that
    /// can't be written, as the C library reports them.
    fn network(error: NetworkExportError) -> Self {
        match error {
            NetworkExportError::Request(error) => Self::route(&error),
            error @ NetworkExportError::Io { .. } => {
                Self::new(Kind::InvalidRequest, "io", error.to_string())
            }
        }
    }

    fn code(&self) -> &str {
        self.error["code"].as_str().unwrap_or("internal")
    }

    /// The `wayfarer.errors` exception for this failure, carrying the code
    /// and the whole error object.
    fn into_py_err(self, py: Python<'_>) -> PyErr {
        let class = match (self.kind, self.code()) {
            (Kind::Cancelled, "deadline_exceeded") => "DeadlineExceededError",
            (Kind::Cancelled, _) => "CancelledError",
            (Kind::InvalidRequest, _) => "InvalidRequestError",
            (Kind::Package, _) => "PackageError",
            (Kind::Route, _) => "RouteError",
            (Kind::Compile, _) => "CompileError",
            (Kind::Internal, _) => "InternalError",
        };
        let message = self.error["message"].as_str().unwrap_or("").to_owned();
        let code = self.code().to_owned();
        let raised = (|| -> PyResult<PyErr> {
            let class = py.import("wayfarer.errors")?.getattr(class)?;
            let details = pythonize::pythonize(py, &self.error)?;
            Ok(PyErr::from_value(class.call1((message, code, details))?))
        })();
        raised.unwrap_or_else(|error| error)
    }
}

/// The error code of a route error, as the C library reports it. When the
/// engine gains `RouteError::code()` (one table for every binding), this
/// becomes a call to it.
fn route_error_code(error: &RouteError) -> &'static str {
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

/// A call's outcome: a Python error raised in Python code (a progress
/// callback, Ctrl-C) or a failure of the engine.
enum CallError {
    Python(PyErr),
    Failure(Failure),
}

impl From<Failure> for CallError {
    fn from(failure: Failure) -> Self {
        Self::Failure(failure)
    }
}

impl From<PyErr> for CallError {
    fn from(error: PyErr) -> Self {
        Self::Python(error)
    }
}

impl CallError {
    fn into_py_err(self, py: Python<'_>) -> PyErr {
        match self {
            Self::Python(error) => error,
            Self::Failure(failure) => failure.into_py_err(py),
        }
    }
}

// ---------------------------------------------------------------------------
// Requests and results

/// A parsed request and the warnings it drew (`{"code", "path",
/// "message"}`): unknown keys, snake_case aliases, deprecated values.
struct Parsed<T> {
    request: T,
    warnings: Vec<Warning>,
}

/// Reads a request: a dict (any JSON-like Python value) or JSON text, as the
/// engine's serde type, through `wayfarer::wire` (an optional top-level
/// `apiVersion`; unknown keys, aliases and deprecated values draw warnings).
fn parse_request<T: DeserializeOwned>(
    request: &Bound<'_, PyAny>,
    what: &str,
) -> Result<Parsed<T>, Failure> {
    parse_request_with(request, what, wire::from_value)
}

/// [`parse_request`] with another `wire` reader (a route, scenario or
/// criticality request's overlay-set fields sit beside the engine
/// request's own).
fn parse_request_with<T>(
    request: &Bound<'_, PyAny>,
    what: &str,
    parse: impl FnOnce(Value) -> Result<wire::Parsed<T>, WireError>,
) -> Result<Parsed<T>, Failure> {
    parse_value_with(request_value(request, what)?, what, parse)
}

/// A request as JSON: a dict (any JSON-like Python value) or JSON text.
fn request_value(request: &Bound<'_, PyAny>, what: &str) -> Result<Value, Failure> {
    if let Ok(text) = request.cast::<PyString>() {
        let text = text
            .to_str()
            .map_err(|error| Failure::invalid(format!("{what}: {error}")))?;
        serde_json::from_str(text).map_err(|error| Failure::invalid(format!("{what}: {error}")))
    } else {
        pythonize::depythonize(request)
            .map_err(|error| Failure::invalid(format!("{what}: {error}")))
    }
}

/// [`parse_request_with`] on a request already read as JSON.
fn parse_value_with<T>(
    value: Value,
    what: &str,
    parse: impl FnOnce(Value) -> Result<wire::Parsed<T>, WireError>,
) -> Result<Parsed<T>, Failure> {
    let parsed = parse(value).map_err(|error| {
        let mut failure = Failure::new(
            Kind::InvalidRequest,
            error.code(),
            format!("{what}: {error}"),
        );
        if let WireError::UnsupportedApiVersion { .. } = error {
            failure.error[wire::API_VERSION_KEY] = json!(wire::API_VERSION);
        }
        failure
    })?;
    Ok(Parsed {
        request: parsed.request,
        warnings: parsed.warnings,
    })
}

/// A result as Python objects (dicts, lists, floats, ...), straight from the
/// engine's serde type (camelCase keys, snake_case enum values), with the
/// request's `warnings` raised as `wayfarer.errors.WayfarerWarning`s. The
/// one place results are written: `wire::stamped(value, &warnings)`
/// (`apiVersion` and `warnings` ahead of the result's keys), as the C
/// library does.
fn respond<T: Serialize>(py: Python<'_>, value: &T, warnings: &[Warning]) -> PyResult<Py<PyAny>> {
    let result = pythonize::pythonize(py, &wire::stamped(value, warnings))?.unbind();
    if !warnings.is_empty() {
        let warnings = pythonize::pythonize(py, warnings)?;
        py.import("wayfarer.errors")?
            .getattr("_warn")?
            .call1((warnings,))?;
    }
    Ok(result)
}

/// A value of this module's own (package info, verification, versions) as
/// Python objects.
fn to_python<T: Serialize>(py: Python<'_>, value: &T) -> PyResult<Py<PyAny>> {
    Ok(pythonize::pythonize(py, value)?.unbind())
}

fn parse_profile(profile: &str) -> Result<MobilityProfile, Failure> {
    serde_json::from_value(Value::String(profile.to_owned()))
        .map_err(|_| Failure::invalid(format!("unknown profile {profile:?}")))
}

// ---------------------------------------------------------------------------
// Cancellation

/// Cancels the requests it is passed to, from any thread. Several requests
/// may share one; a cancelled token stays cancelled.
#[pyclass(frozen, module = "wayfarer._wayfarer")]
struct CancelToken {
    token: wayfarer::CancelToken,
}

#[pymethods]
impl CancelToken {
    #[new]
    fn new() -> Self {
        Self {
            token: wayfarer::CancelToken::new(),
        }
    }

    /// Cancels every request using this token: running ones stop with
    /// `CancelledError`, later ones fail at once.
    fn cancel(&self) {
        self.token.cancel();
    }

    /// Whether `cancel` has been called.
    #[getter]
    fn cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    fn __repr__(&self) -> String {
        format!("CancelToken(cancelled={})", self.token.is_cancelled())
    }
}

/// The deadline of a timeout in seconds.
fn deadline(timeout: Option<f64>) -> Result<Option<Instant>, Failure> {
    match timeout {
        None => Ok(None),
        Some(seconds) if seconds.is_finite() && seconds >= 0.0 => {
            // A timeout beyond the clock's range never passes.
            Ok(Duration::try_from_secs_f64(seconds)
                .ok()
                .and_then(|timeout| Instant::now().checked_add(timeout)))
        }
        Some(seconds) => Err(Failure::invalid(format!(
            "timeout must be a finite, non-negative number of seconds, not {seconds}"
        ))),
    }
}

/// Runs `body` with the GIL released and a cancellation of its own, which
/// the caller's `cancel` token, its `timeout` and (on the signal thread)
/// Ctrl-C stop. `body` puts the cancellation in its request.
///
/// With a token or on the signal thread, `body` runs on a worker thread
/// while this one watches the token and Python's signals; otherwise it runs
/// here.
fn run<T: Send>(
    py: Python<'_>,
    cancel: Option<&CancelToken>,
    timeout: Option<f64>,
    body: impl FnOnce(RouteCancellation) -> Result<T, Failure> + Send,
) -> PyResult<T> {
    let deadline = deadline(timeout).map_err(|failure| failure.into_py_err(py))?;
    let token = wayfarer::CancelToken::new();
    let mut cancellation = RouteCancellation::default().with_token(token.clone());
    if let Some(deadline) = deadline {
        cancellation = cancellation.with_deadline(deadline);
    }
    let user = cancel.map(|cancel| cancel.token.clone());
    if user
        .as_ref()
        .is_some_and(wayfarer::CancelToken::is_cancelled)
    {
        token.cancel();
    }
    let watch_signals = SIGNAL_THREAD.get() == Some(&std::thread::current().id());
    if user.is_none() && !watch_signals {
        return py
            .detach(|| body(cancellation))
            .map_err(|failure| failure.into_py_err(py));
    }
    let outcome: Result<T, CallError> = py.detach(|| {
        std::thread::scope(|scope| {
            let (sender, receiver) = mpsc::channel();
            // The stack a main thread would have; the request would
            // otherwise have run on the caller's thread.
            let spawned = std::thread::Builder::new()
                .name("wayfarer-request".into())
                .stack_size(WORKER_STACK_BYTES)
                .spawn_scoped(scope, move || {
                    let _ = sender.send(body(cancellation));
                });
            if let Err(error) = spawned {
                return Err(CallError::Failure(Failure::internal(format!(
                    "could not start the request's thread: {error}"
                ))));
            }
            let mut interrupted = None;
            loop {
                match receiver.recv_timeout(POLL) {
                    Ok(result) => {
                        return match interrupted {
                            Some(error) => Err(CallError::Python(error)),
                            None => result.map_err(CallError::Failure),
                        };
                    }
                    // The worker panicked; the scope raises it as a
                    // PanicException once it has joined.
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(CallError::Failure(Failure::internal(
                            "the request's thread panicked",
                        )));
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                if user
                    .as_ref()
                    .is_some_and(wayfarer::CancelToken::is_cancelled)
                {
                    token.cancel();
                }
                if watch_signals
                    && interrupted.is_none()
                    && let Err(error) = Python::attach(|py| py.check_signals())
                {
                    // Stop the request, then raise the KeyboardInterrupt once
                    // it has returned.
                    token.cancel();
                    interrupted = Some(error);
                }
            }
        })
    });
    outcome.map_err(|error| error.into_py_err(py))
}

// ---------------------------------------------------------------------------
// The engine

/// An open routing package and the engine over it: route, matrix, nearest,
/// trip, isochrone, map matching, snap, hazard scenario, criticality and SAR
/// requests as dicts.
///
/// Thread safe: one engine serves any number of Python threads at once, and
/// each search runs with the GIL released.
#[pyclass(frozen, subclass, module = "wayfarer._wayfarer", name = "Engine")]
struct NativeEngine {
    engine: RwLock<Option<Arc<RoutingEngine>>>,
    path: PathBuf,
    /// The traffic speeds documents bound last (see `traffic`).
    traffic: traffic::TrafficCache,
}

impl NativeEngine {
    /// The engine, or `InvalidRequestError` once closed.
    fn engine(&self) -> Result<Arc<RoutingEngine>, Failure> {
        self.engine
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| Failure::invalid("the engine is closed"))
    }

    /// Runs `body` on the engine and returns its result as Python objects.
    fn call<T: Serialize + Send>(
        &self,
        py: Python<'_>,
        warnings: &[Warning],
        cancel: Option<&CancelToken>,
        timeout: Option<f64>,
        body: impl FnOnce(&RoutingEngine, RouteCancellation) -> Result<T, Failure> + Send,
    ) -> PyResult<Py<PyAny>> {
        let engine = self.engine().map_err(|failure| failure.into_py_err(py))?;
        let result = run(py, cancel, timeout, |cancellation| {
            body(&engine, cancellation)
        })?;
        respond(py, &result, warnings)
    }
}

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

/// A matrix's cancelled cells as the cancellation error: a cancelled matrix
/// fails every searchable cell alike, as in the C library.
fn matrix_cancelled(matrix: &wayfarer::RouteMatrixResult) -> Option<Failure> {
    matrix.cells.iter().find_map(|cell| {
        let deadline_exceeded = match cell.failure_reason.as_deref() {
            Some("cancelled") => false,
            Some("deadline_exceeded") => true,
            _ => return None,
        };
        Some(Failure::route(&RouteError::Cancelled { deadline_exceeded }))
    })
}

#[pymethods]
impl NativeEngine {
    /// Opens the routing package at `path`.
    ///
    /// `memory_profile` is `"desktop"` (the default) or `"mobile"`;
    /// `memory_budget_bytes` bounds the memory kept between requests;
    /// `matrix_preparation_bytes` the memory a large matrix may take to
    /// prepare turn potentials for itself and later ones;
    /// `trust_token` (from `wayfarer.verify` of the same file) skips the
    /// checks that verify ran; `warm_up` builds what a first drive needs on a
    /// background thread.
    #[new]
    #[pyo3(signature = (path, *, memory_profile = "desktop", memory_budget_bytes = None, matrix_preparation_bytes = None, trust_token = None, warm_up = false))]
    fn new(
        py: Python<'_>,
        path: PathBuf,
        memory_profile: &str,
        memory_budget_bytes: Option<u64>,
        matrix_preparation_bytes: Option<u64>,
        trust_token: Option<String>,
        warm_up: bool,
    ) -> PyResult<Self> {
        let opened = py
            .detach(|| -> Result<RoutingPackage, Failure> {
                let memory_profile: RoutePackageMemoryProfile = serde_json::from_value(
                    Value::String(memory_profile.to_owned()),
                )
                .map_err(|_| {
                    Failure::invalid(format!(
                        "memory_profile must be \"desktop\" or \"mobile\", not {memory_profile:?}"
                    ))
                })?;
                let validation = match trust_token {
                    Some(token) => PackageValidation::Trusted(token),
                    None => PackageValidation::Full,
                };
                let opened = RoutingPackage::open_with(&path, memory_profile, &validation)
                    .map_err(Failure::package)?;
                if let Some(budget) = memory_budget_bytes {
                    opened.set_memory_budget(Some(usize::try_from(budget).unwrap_or(usize::MAX)));
                }
                if let Some(limit) = matrix_preparation_bytes {
                    opened
                        .set_matrix_preparation_limit(usize::try_from(limit).unwrap_or(usize::MAX));
                }
                Ok(opened)
            })
            .map_err(|failure| failure.into_py_err(py))?;
        let opened = Arc::new(opened);
        if warm_up {
            // Dropping the handle lets the warm-up run on to its end.
            let _ = opened.warm_up_in_background();
        }
        Ok(Self {
            engine: RwLock::new(Some(Arc::new(RoutingEngine::from_package(opened)))),
            path,
            traffic: traffic::TrafficCache::default(),
        })
    }

    /// The package's path.
    #[getter]
    fn path(&self) -> PathBuf {
        self.path.clone()
    }

    /// Whether `close` has been called.
    #[getter]
    fn closed(&self) -> bool {
        self.engine
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
    }

    /// Releases the package. Requests in flight finish first; later ones
    /// raise `InvalidRequestError`. Closing twice is harmless.
    fn close(&self) {
        self.engine
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.traffic.clear();
    }

    /// The package's info: format and costing versions, graph id, country,
    /// dataset and content hashes, counts, memory, quality and SAR
    /// capability.
    fn info(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let engine = self.engine().map_err(|failure| failure.into_py_err(py))?;
        to_python(py, &package_info(engine.package()))
    }

    /// Routes a `RouteWorkflowRequest` (`schema/route-request.json`): two or
    /// more locations, a profile, overlays and options. Returns the route
    /// result; a failed leg raises with its `segmentIndex` and the search's
    /// `diagnostics` in the error's `details`.
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn route(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } =
            parse_request_with(request, "request", RouteWorkflowRequest::from_wire_value)
                .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.route.options.cancellation = cancellation;
                self.traffic
                    .apply(engine, &mut request.route.traffic_speeds);
                let package = engine.package();
                let source = RouteWorkflowSourceContext {
                    source_id: RoutingSourceId::new(package.graph_id())
                        .or_else(|_| RoutingSourceId::new("package"))
                        .map_err(|error| Failure::internal(error.to_string()))?,
                    revision: package.dataset_hash().to_string(),
                    cache_hit: false,
                };
                compile_route_workflow(engine, source, request).map_err(Failure::workflow)
            },
        )
    }

    /// Answers a `RouteMatrixRequest` (`schema/matrix-request.json`).
    /// Unreachable cells are reported per cell, not raised; at most 250,000
    /// cells.
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn matrix(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } = parse_request::<RouteMatrixRequest>(request, "request")
            .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.validate().map_err(|error| Failure::route(&error))?;
                request.options.cancellation = cancellation;
                self.traffic.apply(engine, &mut request.traffic_speeds);
                let matrix = engine.matrix(request);
                match matrix_cancelled(&matrix) {
                    Some(failure) => Err(failure),
                    None => Ok(matrix),
                }
            },
        )
    }

    /// Answers a `NearestRequest` (`schema/nearest-request.json`): the `k`
    /// targets cheapest to reach from the source (or to reach it from, with
    /// `"direction": "to_source"`), cheapest first. At most 10,000 targets.
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn nearest(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } = parse_request::<NearestRequest>(request, "request")
            .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.options.cancellation = cancellation;
                self.traffic.apply(engine, &mut request.traffic_speeds);
                engine
                    .nearest(request)
                    .map_err(|error| Failure::route(&error))
            },
        )
    }

    /// Answers an `OptimizeTripRequest` (`schema/optimize-trip-request.json`):
    /// the cheapest order to visit up to 12 stops.
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn trip(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } = parse_request::<OptimizeTripRequest>(request, "request")
            .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.options.cancellation = cancellation;
                self.traffic.apply(engine, &mut request.traffic_speeds);
                engine
                    .optimize_trip(request)
                    .map_err(|error| Failure::route(&error))
            },
        )
    }

    /// Answers a `RouteIsochroneRequest` (`schema/isochrone-request.json`):
    /// what is reachable within each contour, as edges, boundary fragments
    /// and (with `polygons`) GeoJSON MultiPolygons.
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn isochrone(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } =
            parse_request::<RouteIsochroneRequest>(request, "request")
                .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.options.cancellation = cancellation;
                self.traffic.apply(engine, &mut request.traffic_speeds);
                engine
                    .isochrone(request)
                    .map_err(|error| Failure::route(&error))
            },
        )
    }

    /// Answers a `RouteAreaIsochroneRequest`
    /// (`schema/area-isochrone-request.json`): an isochrone whose origin is
    /// a polygon (`area`, a ring of points).
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn area_isochrone(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } =
            parse_request::<RouteAreaIsochroneRequest>(request, "request")
                .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.options.cancellation = cancellation;
                self.traffic.apply(engine, &mut request.traffic_speeds);
                engine
                    .area_isochrone(request)
                    .map_err(|error| Failure::route(&error))
            },
        )
    }

    /// Matches a GPS trace, a `MapMatchRequest`
    /// (`schema/map-match-request.json`), onto the roads. A trace with no
    /// matchable sample raises `RouteError` with code `no_match`.
    #[pyo3(name = "match", signature = (request, *, timeout = None, cancel = None))]
    fn map_match(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } = parse_request::<MapMatchRequest>(request, "request")
            .map_err(|failure| failure.into_py_err(py))?;
        if request.samples.is_empty() {
            return Err(Failure::invalid("request: samples is empty").into_py_err(py));
        }
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.cancellation = cancellation;
                engine
                    .map_match(request)
                    .map_err(|error| Failure::route(&error))
            },
        )
    }

    /// Snaps a point onto the roads its profile may use, a `SnapRequest`
    /// (`schema/snap-request.json`). Returns the candidates, best first (no
    /// candidate is not an error).
    fn snap(&self, py: Python<'_>, request: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } = parse_request::<SnapRequest>(request, "request")
            .map_err(|failure| failure.into_py_err(py))?;
        self.call(py, &warnings, None, None, |engine, _| {
            request.validate().map_err(|error| Failure::route(&error))?;
            Ok(engine.snap(request))
        })
    }

    /// Projects geometry onto the package's edges, a `ProjectRequest`
    /// (`schema/project-request.json`), as a route overlay with that
    /// geometry would be.
    fn project(&self, py: Python<'_>, request: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } = parse_request::<ProjectRequest>(request, "request")
            .map_err(|failure| failure.into_py_err(py))?;
        self.call(py, &warnings, None, None, |engine, _| {
            if request.points.is_empty() || request.points.len() > limits::MAX_ROUTE_OVERLAY_POINTS
            {
                return Err(Failure::invalid("request: points"));
            }
            request.validate().map_err(|error| Failure::route(&error))?;
            Ok(engine.project(&request))
        })
    }

    /// The duration and distance from `sources[i]` to `targets[i]` for every
    /// `i`: pairs, not a matrix. Points are `(lat, lng)`. Returns
    /// `{"durationS": [...], "distanceM": [...], "failureReason": [...]}`,
    /// with `None` where a pair has no path. Pairs that share a source run
    /// as one row of a matrix.
    #[pyo3(signature = (sources, targets, profile = "wheeled", *, timeout = None, cancel = None))]
    fn pairwise(
        &self,
        py: Python<'_>,
        sources: Vec<(f64, f64)>,
        targets: Vec<(f64, f64)>,
        profile: &str,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        if sources.len() != targets.len() {
            return Err(Failure::invalid(format!(
                "sources ({}) and targets ({}) differ in length",
                sources.len(),
                targets.len()
            ))
            .into_py_err(py));
        }
        let profile = parse_profile(profile).map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &[],
            cancel.as_deref(),
            timeout,
            |engine, cancellation| pairwise(engine, &sources, &targets, profile, &cancellation),
        )
    }

    /// Predicts where a missing person could be, a `ReachRequest`
    /// (`schema/sar-reach-request.json`).
    #[cfg(feature = "sar")]
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn sar_reach(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } =
            parse_request::<wayfarer_sar::ReachRequest>(request, "request")
                .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.options.cancellation = cancellation;
                wayfarer_sar::predict_reach(engine, &request).map_err(|error| Failure::sar(&error))
            },
        )
    }

    /// Plans teams onto search segments, a `TeamPlanRequest`
    /// (`schema/sar-teams-request.json`).
    #[cfg(feature = "sar")]
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn sar_plan_teams(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } =
            parse_request::<wayfarer_sar::TeamPlanRequest>(request, "request")
                .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.options.cancellation = cancellation;
                wayfarer_sar::plan_teams(engine, &request).map_err(|error| Failure::sar(&error))
            },
        )
    }

    /// Applies team tracks and search effort to a probability map, a
    /// `CoverageRequest` (`schema/sar-coverage-request.json`).
    #[cfg(feature = "sar")]
    fn sar_coverage(&self, py: Python<'_>, request: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } =
            parse_request::<wayfarer_sar::CoverageRequest>(request, "request")
                .map_err(|failure| failure.into_py_err(py))?;
        self.call(py, &warnings, None, None, |engine, _| {
            wayfarer_sar::apply_coverage(engine, &request).map_err(|error| Failure::sar(&error))
        })
    }

    /// Compares a base query with and without a hazard scenario, a
    /// `ScenarioRequest` with optional `overlaySets`
    /// (`schema/scenario-request.json`): `{"base": {"matrix" | "nearest" |
    /// "isochrone": ...}, "overlays", "overlaySets", "pointsOfInterest",
    /// "onlyChanged", "minChangeS"}`. Returns the `ScenarioResult`: per
    /// matrix cell or place the travel before and after with a status
    /// (`unchanged`, `slower`, `faster`, `cut_off`, `reconnected`,
    /// `unreachable`) and a summary, or per isochrone contour the roads and
    /// area lost and gained; `overlaySets` says how each set applied.
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn scenario(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } =
            parse_request_with(request, "request", ScenarioWorkflowRequest::from_wire_value)
                .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.scenario.cancellation = cancellation;
                match &mut request.scenario.base {
                    ScenarioBase::Matrix(base) => {
                        self.traffic.apply(engine, &mut base.traffic_speeds)
                    }
                    ScenarioBase::Isochrone(base) => {
                        self.traffic.apply(engine, &mut base.traffic_speeds)
                    }
                    ScenarioBase::Nearest(_) => {}
                }
                wayfarer_service::compare_scenario(engine, request).map_err(Failure::hazard)
            },
        )
    }

    /// Closes candidate roads one at a time and ranks them by what each
    /// closure costs a set of trips, a `CriticalityRequest` with optional
    /// `overlaySets` (`schema/criticality-request.json`): `{"origins",
    /// "destinations"}` or `{"places", "facilities"}`, `"profile"`,
    /// `"candidates": {"edges", "osmWayIds", "geometries", "auto"}`,
    /// `"overlays"` (standing conditions), `"rankBy"`, `"limit"`,
    /// `"timeBudgetMs"`, ... Returns the `CriticalityResult`.
    ///
    /// `timeBudgetMs`, `timeout` and `cancel` stop the scan with the
    /// candidates evaluated so far (`"complete": false`, `"stopped"`), not
    /// an error; only a baseline they stop raises. Ctrl-C still raises
    /// `KeyboardInterrupt`.
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn criticality(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } = parse_request_with(
            request,
            "request",
            CriticalityWorkflowRequest::from_wire_value,
        )
        .map_err(|failure| failure.into_py_err(py))?;
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.criticality.cancellation = cancellation;
                wayfarer_service::scan_criticality(engine, request).map_err(Failure::hazard)
            },
        )
    }

    /// Writes the package's road network as GIS layers, a
    /// `NetworkExportFileRequest` (`schema/network-export-request.json`):
    /// `{"path", "layers", "profiles", "bbox", "format", "costing"}`.
    /// `layers` are `edges` (every edge with its road class, names, flags
    /// and each profile's access, one-way, speed, time and cost),
    /// `components`, `unreachable` and `restrictions`, or `all`.
    ///
    /// With `path`, the features are streamed to the file (several layers
    /// to `path` with `-<layer>` added to its name each) and the result is
    /// the `NetworkExportSummary`; a failed or cancelled export leaves no
    /// file under its name. Without `path`, the result is the summary with
    /// the features as a GeoJSON FeatureCollection under `"collection"`
    /// (each feature with a `networkLayer` property when there are several
    /// layers): the format must then be GeoJSON.
    #[pyo3(signature = (request, *, timeout = None, cancel = None))]
    fn export_network(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let mut value =
            request_value(request, "request").map_err(|failure| failure.into_py_err(py))?;
        let to_file = value.get("path").is_some_and(|path| !path.is_null());
        if to_file {
            let Parsed { request, warnings } = parse_value_with(
                value,
                "request",
                wire::from_value::<NetworkExportFileRequest>,
            )
            .map_err(|failure| failure.into_py_err(py))?;
            if request.path.is_empty() {
                return Err(Failure::invalid("request: path is empty").into_py_err(py));
            }
            return self.call(
                py,
                &warnings,
                cancel.as_deref(),
                timeout,
                |engine, cancellation| {
                    let mut request = request;
                    request.request.cancellation = cancellation;
                    engine
                        .export_network_to_path(
                            &request.request,
                            std::path::Path::new(&request.path),
                        )
                        .map_err(Failure::network)
                },
            );
        }
        if let Some(object) = value.as_object_mut() {
            object.remove("path");
        }
        let Parsed { request, warnings } =
            parse_value_with(value, "request", wire::from_value::<NetworkExportRequest>)
                .map_err(|failure| failure.into_py_err(py))?;
        if request
            .format
            .is_some_and(|format| format != NetworkExportFormat::Geojson)
        {
            return Err(Failure::invalid(
                "request: only GeoJSON is returned in memory; give a path to write CSV or a \
                 GeoJSON sequence",
            )
            .into_py_err(py));
        }
        self.call(
            py,
            &warnings,
            cancel.as_deref(),
            timeout,
            |engine, cancellation| {
                let mut request = request;
                request.cancellation = cancellation;
                request.format = Some(NetworkExportFormat::Geojson);
                let mut bytes = Vec::new();
                let summary = engine
                    .write_network(&request, &mut bytes)
                    .map_err(Failure::network)?;
                let collection: Value = serde_json::from_slice(&bytes)
                    .map_err(|error| Failure::internal(format!("network GeoJSON: {error}")))?;
                let mut result = serde_json::to_value(&summary)
                    .map_err(|error| Failure::internal(error.to_string()))?;
                result["collection"] = collection;
                Ok(result)
            },
        )
    }

    /// Computes a travel-time raster, a `TravelTimeRasterRequest`
    /// (`schema/travel-time-raster-request.json`): minutes (or seconds) to
    /// the nearest of `facilities` for every cell of `grid`, over the roads
    /// and the ground between them, with optional road-distance and
    /// facility bands.
    ///
    /// With `path`, the raster is written there as a GeoTIFF (Deflate
    /// unless `compress=False`; written beside and renamed into place) and
    /// the result is the `TravelTimeRasterSummary` with `output` and
    /// `bytes`. Without it, the summary carries the cells under `samples`:
    /// little-endian `float32` (or `uint32` for a lone facility band)
    /// values, row by row from the north, one per band for each cell.
    /// `terrain` is a terrain file (`compile_terrain`): the off-road leg is
    /// then walked over its surface instead of a straight line.
    #[pyo3(signature = (request, *, path = None, terrain = None, compress = true, timeout = None, cancel = None))]
    fn travel_time_raster(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        path: Option<PathBuf>,
        terrain: Option<PathBuf>,
        compress: bool,
        timeout: Option<f64>,
        cancel: Option<PyRef<'_, CancelToken>>,
    ) -> PyResult<Py<PyAny>> {
        let Parsed { request, warnings } =
            parse_request::<TravelTimeRasterRequest>(request, "request")
                .map_err(|failure| failure.into_py_err(py))?;
        let engine = self.engine().map_err(|failure| failure.into_py_err(py))?;
        let output = match path {
            Some(path) => raster::Output::File { path, compress },
            None => raster::Output::Memory,
        };
        let computed = run(py, cancel.as_deref(), timeout, |cancellation| {
            raster::compute(&engine, request, terrain.as_deref(), output, cancellation)
        })?;
        let result = respond(py, &computed.summary, &warnings)?;
        if let Some(samples) = computed.samples {
            result
                .bind(py)
                .set_item("samples", pyo3::types::PyBytes::new(py, &samples))?;
        }
        Ok(result)
    }

    /// Binds a traffic speeds document (`schema/traffic-speeds.json`, as a
    /// dict or JSON text) to this package: resolves every rule's edges and
    /// OSM ways once and reports what did not resolve. Requests that carry
    /// the same document as `trafficSpeeds` then reuse the binding (the
    /// engine keeps the last few). Returns `{"packageHash", "complete",
    /// "hasTimeBands", "edgeCount", "rules": [{"index", "id", "edgeCount",
    /// "unresolvedEdgeIds", "unresolvedOsmWayIds", "datasetMismatch"}]}`.
    fn bind_traffic_speeds(
        &self,
        py: Python<'_>,
        speeds: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let value = request_value(speeds, "speeds").map_err(|failure| failure.into_py_err(py))?;
        let (document, warnings) =
            traffic::parse_document(value).map_err(|failure| failure.into_py_err(py))?;
        self.call(py, &warnings, None, None, |engine, _| {
            let bound = self.traffic.bind(engine, &document).map_err(|error| {
                Failure::new(
                    Kind::InvalidRequest,
                    "invalid_traffic_speeds",
                    error.to_string(),
                )
            })?;
            Ok(traffic::binding_report(&bound))
        })
    }

    /// The UTC time (ms since the epoch) of a wall-clock time in the
    /// package's time zone, given as milliseconds since the epoch read on
    /// the local clock: what `departureAtMs` takes for "Tuesday 08:00
    /// local". Daylight saving follows the package's zone rules.
    fn utc_ms_from_local_ms(&self, py: Python<'_>, local_ms: i64) -> PyResult<i64> {
        let engine = self.engine().map_err(|failure| failure.into_py_err(py))?;
        Ok(engine.utc_ms_from_local_ms(local_ms))
    }

    fn __repr__(&self) -> String {
        let state = if self.closed() { ", closed" } else { "" };
        format!("Engine({:?}{state})", self.path.display().to_string())
    }
}

/// [`NativeEngine::pairwise`]: one matrix row per distinct source, over the
/// distinct targets of its pairs.
fn pairwise(
    engine: &RoutingEngine,
    sources: &[(f64, f64)],
    targets: &[(f64, f64)],
    profile: MobilityProfile,
    cancellation: &RouteCancellation,
) -> Result<Value, Failure> {
    let key = |(lat, lng): (f64, f64)| (lat.to_bits(), lng.to_bits());
    let mut rows: std::collections::BTreeMap<(u64, u64), Vec<usize>> = Default::default();
    for (index, &source) in sources.iter().enumerate() {
        rows.entry(key(source)).or_default().push(index);
    }
    let mut duration = vec![Value::Null; sources.len()];
    let mut distance = vec![Value::Null; sources.len()];
    let mut failure = vec![Value::Null; sources.len()];
    for pairs in rows.values() {
        let (lat, lng) = sources[pairs[0]];
        let mut distinct: Vec<(f64, f64)> = Vec::new();
        let mut column: std::collections::HashMap<(u64, u64), usize> = Default::default();
        let columns: Vec<usize> = pairs
            .iter()
            .map(|&pair| {
                *column.entry(key(targets[pair])).or_insert_with(|| {
                    distinct.push(targets[pair]);
                    distinct.len() - 1
                })
            })
            .collect();
        let mut cells = Vec::with_capacity(distinct.len());
        for chunk in distinct.chunks(limits::MAX_MATRIX_CELLS) {
            let mut request = RouteMatrixRequest::new(
                vec![GeoPoint::new(lat, lng)],
                chunk
                    .iter()
                    .map(|&(lat, lng)| GeoPoint::new(lat, lng))
                    .collect(),
                profile,
            );
            request.validate().map_err(|error| Failure::route(&error))?;
            request.options.cancellation = cancellation.clone();
            let matrix = engine.matrix(request);
            if let Some(failure) = matrix_cancelled(&matrix) {
                return Err(failure);
            }
            let mut row = matrix.cells;
            row.sort_by_key(|cell| cell.target_index);
            cells.extend(row);
        }
        for (&pair, &column) in pairs.iter().zip(&columns) {
            let cell = &cells[column];
            duration[pair] = json!(cell.duration_s);
            distance[pair] = json!(cell.distance_m);
            failure[pair] = json!(cell.failure_reason);
        }
    }
    Ok(json!({ "durationS": duration, "distanceM": distance, "failureReason": failure }))
}

// ---------------------------------------------------------------------------
// Module functions

/// Checks a package file end to end (every section against its checksum).
/// Returns the dataset and content hashes, length, sections and the
/// `trustToken` for `Engine(..., trust_token=...)`.
#[pyfunction]
fn verify(py: Python<'_>, path: PathBuf) -> PyResult<Py<PyAny>> {
    let verification = py
        .detach(|| RoutingPackage::verify(&path))
        .map_err(|error| Failure::package(error).into_py_err(py))?;
    let value = json!({
        "datasetHash": verification.dataset_hash,
        "contentHash": verification.content_hash,
        "byteLen": verification.byte_len,
        "trustToken": verification.trust_token,
        "sections": verification.sections.iter().map(|section| json!({
            "name": section.name,
            "byteLen": section.byte_len,
            "blake3": section.blake3_hex,
        })).collect::<Vec<_>>(),
    });
    to_python(py, &value)
}

/// The library's versions: the crates', the package formats it reads, its
/// costing model, and whether it has SAR planning.
#[pyfunction]
fn versions(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let value = json!({
        "library": env!("CARGO_PKG_VERSION"),
        "readableFormats": [
            wayfarer_package::format::MIN_READ_FORMAT_VERSION,
            wayfarer::ROUTING_PACKAGE_FORMAT_VERSION,
        ],
        "costingModel": wayfarer_costing::COSTING_MODEL_VERSION,
        "compiler": true,
        "terrain": true,
        "sar": cfg!(feature = "sar"),
    });
    to_python(py, &value)
}

/// Compiles a `CompileRequest` (`schema/compile-request.json`: `input`,
/// `output`, `country`, `graphId`, `threads`, ...) and returns the
/// `CompileResult`. `progress`, if given, is called with each new progress
/// dict (`stage`, `stageFraction`, `overall`, `message`) on the calling
/// thread; an exception it raises cancels the compile and propagates. The
/// compile runs with the GIL released.
#[pyfunction(name = "compile_request")]
#[pyo3(signature = (request, *, progress = None, timeout = None, cancel = None))]
fn compile_request(
    py: Python<'_>,
    request: &Bound<'_, PyAny>,
    progress: Option<Bound<'_, PyAny>>,
    timeout: Option<f64>,
    cancel: Option<PyRef<'_, CancelToken>>,
) -> PyResult<Py<PyAny>> {
    let outcome = compile_inner(py, request, progress, timeout, cancel.as_deref());
    match outcome {
        Ok((result, warnings)) => respond(py, &result, &warnings),
        Err(error) => Err(error.into_py_err(py)),
    }
}

fn compile_inner(
    py: Python<'_>,
    request: &Bound<'_, PyAny>,
    progress: Option<Bound<'_, PyAny>>,
    timeout: Option<f64>,
    cancel: Option<&CancelToken>,
) -> Result<(wayfarer_compiler::CompileResult, Vec<Warning>), CallError> {
    let Parsed { request, warnings } = parse_request::<CompileRequest>(request, "request")?;
    let deadline = deadline(timeout)?;
    let token = wayfarer::CancelToken::new();
    let user = cancel.map(|cancel| cancel.token.clone());
    if user
        .as_ref()
        .is_some_and(wayfarer::CancelToken::is_cancelled)
    {
        return Err(Failure::compile(&CompileError::Cancelled).into());
    }
    // A deadline that has already passed fails at once, as a request's does:
    // a small extract can otherwise finish inside the first poll below.
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(Failure::route(&RouteError::Cancelled {
            deadline_exceeded: true,
        })
        .into());
    }
    purge_freed_memory_at_once();
    let job = CompileJob::start(request, token.clone());
    let mut last: Option<Value> = None;
    let mut interrupted: Option<PyErr> = None;
    let mut timed_out = false;
    loop {
        let finished = py.detach(|| {
            let until = Instant::now() + Duration::from_millis(100);
            while !job.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            job.is_finished()
        });
        if interrupted.is_none()
            && let Some(callback) = &progress
        {
            // Progress is stamped as the C library's is (no warnings of its own).
            let current =
                serde_json::to_value(wire::stamped(&job.progress(), &[])).unwrap_or(Value::Null);
            if last.as_ref() != Some(&current) {
                let argument = pythonize::pythonize(py, &current).map_err(PyErr::from)?;
                if let Err(error) = callback.call1((argument,)) {
                    token.cancel();
                    interrupted = Some(error);
                }
                last = Some(current);
            }
        }
        if finished {
            break;
        }
        if interrupted.is_none()
            && let Err(error) = py.check_signals()
        {
            token.cancel();
            interrupted = Some(error);
        }
        if user
            .as_ref()
            .is_some_and(wayfarer::CancelToken::is_cancelled)
        {
            token.cancel();
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) && !token.is_cancelled() {
            token.cancel();
            timed_out = true;
        }
    }
    let result = py.detach(|| job.wait());
    if let Some(error) = interrupted {
        // The callback can raise after a small extract already finished:
        // the call still fails, so it leaves no package, as a cancelled
        // compile doesn't.
        if let Ok(result) = &result {
            let _ = std::fs::remove_file(&result.package);
        }
        return Err(CallError::Python(error));
    }
    match result {
        Ok(result) => Ok((result, warnings)),
        Err(CompileError::Cancelled) if timed_out => Err(Failure::route(&RouteError::Cancelled {
            deadline_exceeded: true,
        })
        .into()),
        Err(error) => Err(Failure::compile(&error).into()),
    }
}

/// Makes mimalloc return freed pages to the system at once rather than after
/// its default 10 ms, as the `wayfarer` binary and the C library do for
/// their compiles: a compile frees each phase's working set in bursts on
/// several threads, and with the delay much of it stays resident under the
/// next phase.
#[cfg(feature = "mimalloc")]
fn purge_freed_memory_at_once() {
    // `mi_option_purge_delay` in mimalloc v2 and v3's `mi_option_e`; the
    // bindings do not name it.
    const MI_OPTION_PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;
    // SAFETY: setting an option is thread safe and takes any value.
    unsafe { libmimalloc_sys::mi_option_set(MI_OPTION_PURGE_DELAY, 0) };
}

#[cfg(not(feature = "mimalloc"))]
fn purge_freed_memory_at_once() {}

/// The JSON Schema directory's names for the request types this module
/// takes, by method, for the Python layer's docs and tests.
fn request_schemas(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let schemas = PyDict::new(py);
    for (method, schema) in [
        ("route", "route-request"),
        ("matrix", "matrix-request"),
        ("nearest", "nearest-request"),
        ("trip", "optimize-trip-request"),
        ("isochrone", "isochrone-request"),
        ("area_isochrone", "area-isochrone-request"),
        ("match", "map-match-request"),
        ("snap", "snap-request"),
        ("project", "project-request"),
        ("scenario", "scenario-request"),
        ("criticality", "criticality-request"),
        ("compile_request", "compile-request"),
        ("export_network", "network-export-request"),
        ("travel_time_raster", "travel-time-raster-request"),
        ("bind_traffic_speeds", "traffic-speeds"),
        #[cfg(feature = "sar")]
        ("sar_reach", "sar-reach-request"),
        #[cfg(feature = "sar")]
        ("sar_plan_teams", "sar-teams-request"),
        #[cfg(feature = "sar")]
        ("sar_coverage", "sar-coverage-request"),
    ] {
        schemas.set_item(method, schema)?;
    }
    Ok(schemas)
}

#[pymodule]
fn _wayfarer(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let _ = SIGNAL_THREAD.set(std::thread::current().id());
    m.add_class::<NativeEngine>()?;
    m.add_class::<CancelToken>()?;
    m.add_function(wrap_pyfunction!(compile_request, m)?)?;
    m.add_function(wrap_pyfunction!(verify, m)?)?;
    m.add_function(wrap_pyfunction!(versions, m)?)?;
    m.add_function(wrap_pyfunction!(traffic::traffic_speeds_from_text, m)?)?;
    m.add_function(wrap_pyfunction!(pace::default_pace_model, m)?)?;
    m.add_function(wrap_pyfunction!(pace::calibrate_pace_tracks, m)?)?;
    m.add_function(wrap_pyfunction!(terrain::compile_terrain, m)?)?;
    m.add("REQUEST_SCHEMAS", request_schemas(m.py())?)?;
    m.add("MAX_MATRIX_CELLS", limits::MAX_MATRIX_CELLS)?;
    m.add("MAX_NEAREST_TARGETS", limits::MAX_NEAREST_TARGETS)?;
    m.add(
        "MAX_CRITICALITY_CANDIDATES",
        limits::MAX_CRITICALITY_CANDIDATES,
    )?;
    m.add("MAX_OVERLAYS", limits::MAX_ROUTE_OVERLAYS)?;
    m.add("MAX_OVERLAY_POINTS", limits::MAX_ROUTE_OVERLAY_POINTS)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
