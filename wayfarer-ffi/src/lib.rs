//! C ABI for the routing engine, version 1 (`include/wayfarer.h`).
//!
//! A host opens a routing package and gets an opaque handle, then sends route,
//! matrix, isochrone, waypoint workflow and map matching requests as JSON (the
//! engine's serde types) and gets JSON back; navigation progress runs on a
//! prepared-route handle. Every call returns a status code; on failure the out
//! string holds an error object `{"code": ..., "message": ...}` (route
//! failures add the search's `diagnostics`). Strings the library returns are
//! freed with [`wayfarer_string_free`]. No panic crosses the boundary.
//!
//! Cancel tokens ([`wayfarer_cancel_token_new`]) are taken by the
//! `_with_cancel` variants and the other long-running request functions:
//! cancelling one, or its deadline passing, stops the request within one
//! cancellation check with [`WAYFARER_CANCELLED`].
//!
//! Package handles, cancel tokens and prepared navigation routes may be used
//! from several threads at once; free each only after every call using it has
//! returned. The header documents ownership and JSON casing per type.
//!
//! The header is `include/wayfarer.h` and `examples/route.c` is a
//! complete C client. From Rust, the same functions are plain `extern "C"`
//! items:
//!
//! ```
//! use wayfarer_ffi::{
//!     WAYFARER_ABI_VERSION, wayfarer_abi_version,
//!     wayfarer_string_free, wayfarer_versions,
//! };
//! use std::ffi::CStr;
//!
//! assert_eq!(wayfarer_abi_version(), WAYFARER_ABI_VERSION);
//!
//! // The library, ABI, readable package formats and costing model, as JSON.
//! let text = wayfarer_versions();
//! let json = unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
//! // SAFETY: `text` came from this library and is freed exactly once.
//! unsafe { wayfarer_string_free(text) };
//! assert!(json.contains("readableFormats"));
//! ```
//!
//! # Stability
//!
//! [`WAYFARER_ABI_VERSION`] changes when the header changes incompatibly.
//! The package formats and costing model the library accepts are those of the engine it wraps (see
//! `wayfarer_versions`); the JSON shapes follow the engine's types.

use std::ffi::{CStr, CString, c_char};
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wayfarer::network::{NetworkExportError, NetworkExportFileRequest};
use wayfarer::raster::{
    GeoTiffCompression, GeoTiffWriter, RasterError, TravelTimeRasterRequest,
    TravelTimeRasterSummary,
};
use wayfarer::wire::{self, Warning, WireError};
use wayfarer::{
    CancelToken, MapMatchRequest, NavigationPositionSample, NearestRequest, OptimizeTripRequest,
    PackageQualityStatus, PackageValidation, PreparedNavigationRoute, ProjectRequest,
    RouteAreaIsochroneRequest, RouteCancellation, RouteError, RouteIsochroneRequest,
    RouteMatrixRequest, RouteNavigationInput, RouteNavigationProgress,
    RouteNavigationProgressOptions, RoutePackageMemoryProfile, RouteResult, RoutingEngine,
    RoutingPackage, RoutingPackageError, SnapRequest, limits,
};
use wayfarer_service::{
    CriticalityWorkflowRequest, HazardError, RouteWorkflowError, RouteWorkflowRequest,
    RouteWorkflowSourceContext, RoutingSourceId, ScenarioWorkflowRequest, compile_route_workflow,
};

// The library's allocator (feature `mimalloc`, on by default): the engine
// makes many small, short-lived allocations per request, which mimalloc serves
// faster than the platform allocators. The benchmark build installs the
// compiler's counting allocator instead.
#[cfg(all(feature = "mimalloc", not(feature = "benchmark-profiling")))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(feature = "compiler")]
mod compile;
#[cfg(feature = "compiler")]
pub use compile::*;
#[cfg(feature = "sar")]
mod sar;
#[cfg(feature = "sar")]
pub use sar::*;

/// The version of this C ABI. It changes when `wayfarer.h` changes
/// incompatibly.
pub const WAYFARER_ABI_VERSION: u32 = 1;

/// Success; the out string holds the result.
pub const WAYFARER_OK: i32 = 0;
/// A null pointer, a string that is not UTF-8, or JSON that does not parse
/// as the request.
pub const WAYFARER_INVALID_ARGUMENT: i32 = 1;
/// The package could not be opened or verified (`code`: `not_found`, `io`,
/// `invalid_package`, `outdated_package`, `package_too_new`, `unsupported`).
pub const WAYFARER_PACKAGE_ERROR: i32 = 2;
/// The request was valid but has no answer (`code`: `no_candidate`, `no_path`,
/// `disconnected`, `search_budget_exceeded`, ...).
pub const WAYFARER_ROUTE_ERROR: i32 = 3;
/// A bug in the library (a caught panic).
pub const WAYFARER_INTERNAL_ERROR: i32 = 4;
/// The request's cancel token was cancelled (`code`: `cancelled`) or its
/// deadline passed (`deadline_exceeded`). Only calls that take a token
/// return it.
pub const WAYFARER_CANCELLED: i32 = 5;

/// An opened routing package. Opaque to C.
pub struct WayfarerPackage {
    engine: RoutingEngine,
}

/// A cancel token with an optional deadline. Opaque to C.
pub struct WayfarerCancelToken {
    token: CancelToken,
    cancellation: RouteCancellation,
}

/// A route prepared for navigation progress. Opaque to C.
pub struct WayfarerNavigationRoute {
    /// Borrows `*input`, so it is dropped first.
    prepared: ManuallyDrop<PreparedNavigationRoute<'static>>,
    /// Owned: from `Box::leak`, freed in `drop`.
    input: NonNull<RouteNavigationInput>,
}

impl Drop for WayfarerNavigationRoute {
    fn drop(&mut self) {
        // SAFETY: `prepared` is dropped once, before the input it borrows,
        // which came from `Box::leak` and is freed once.
        unsafe {
            ManuallyDrop::drop(&mut self.prepared);
            drop(Box::from_raw(self.input.as_ptr()));
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct OpenOptions {
    memory_profile: RoutePackageMemoryProfile,
    /// Start the background warm-up ([`RoutingPackage::warm_up_in_background`]).
    warm_up: bool,
    /// The dirty memory kept between requests at most
    /// ([`RoutingPackage::set_memory_budget`]); absent or null: the memory
    /// profile's default (unbounded on desktop, 64 MiB on mobile).
    memory_budget_bytes: Option<u64>,
    /// The memory a matrix may take to prepare turn potentials for itself
    /// ([`RoutingPackage::set_matrix_preparation_limit`]); absent or null:
    /// the memory profile's default (2 GiB on desktop, none on mobile).
    matrix_preparation_bytes: Option<u64>,
    /// `"full"` (the default) or `{"trusted": "<token>"}`, a `trustToken`
    /// from `wayfarer_verify` of the same file ([`PackageValidation`]).
    validation: OpenValidation,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum OpenValidation {
    #[default]
    Full,
    Trusted(String),
}

impl From<OpenValidation> for PackageValidation {
    fn from(validation: OpenValidation) -> Self {
        match validation {
            OpenValidation::Full => Self::Full,
            OpenValidation::Trusted(token) => Self::Trusted(token),
        }
    }
}

struct Failure {
    status: i32,
    error: Value,
}

impl Failure {
    fn new(status: i32, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            error: json!({ "code": code, "message": message.into() }),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(WAYFARER_INVALID_ARGUMENT, "invalid_argument", message)
    }

    /// Request JSON that could not be read; `unsupported_api_version` also
    /// names the version this library speaks (`"apiVersion"`).
    fn wire(what: &str, error: WireError) -> Self {
        let mut failure = Self::new(
            WAYFARER_INVALID_ARGUMENT,
            error.code(),
            format!("{what}: {error}"),
        );
        if let WireError::UnsupportedApiVersion { .. } = error {
            failure.error[wire::API_VERSION_KEY] = json!(wire::API_VERSION);
        }
        failure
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
        Self::new(WAYFARER_PACKAGE_ERROR, code, error.to_string())
    }

    fn route(error: &RouteError) -> Self {
        let status = if error.is_cancelled() {
            WAYFARER_CANCELLED
        } else if error.is_invalid_request() {
            WAYFARER_INVALID_ARGUMENT
        } else {
            WAYFARER_ROUTE_ERROR
        };
        let code = error.code();
        let mut failure = Self::new(status, code, error.to_string());
        if let RouteError::SarUnavailable { relaxation } = error {
            failure.error["relaxation"] = json!(relaxation);
        }
        failure
    }

    fn workflow(error: RouteWorkflowError) -> Self {
        match error {
            RouteWorkflowError::InvalidRequest(_) => Self::invalid(error.to_string()),
            RouteWorkflowError::RequestTooLarge(_) => Self::new(
                WAYFARER_INVALID_ARGUMENT,
                "request_too_large",
                error.to_string(),
            ),
            RouteWorkflowError::OverlaySet(_) => Self::new(
                WAYFARER_INVALID_ARGUMENT,
                "invalid_overlay_set",
                error.to_string(),
            ),
            RouteWorkflowError::Route(failure) => {
                let mut error = Self::route(&failure.error);
                if let Some(index) = failure.segment_index {
                    error.error["segmentIndex"] = json!(index);
                }
                error.error["diagnostics"] =
                    serde_json::to_value(&failure.diagnostics).expect("diagnostics serialize");
                error
            }
        }
    }

    fn hazard(error: HazardError) -> Self {
        match error {
            HazardError::RequestTooLarge(_) => Self::new(
                WAYFARER_INVALID_ARGUMENT,
                "request_too_large",
                error.to_string(),
            ),
            HazardError::OverlaySet(_) => Self::new(
                WAYFARER_INVALID_ARGUMENT,
                "invalid_overlay_set",
                error.to_string(),
            ),
            HazardError::Route(error) => Self::route(&error),
        }
    }
}

/// Runs `body`, writes its result or error as JSON to `out`, and returns the
/// status. A result is stamped with `apiVersion` and the warnings `body`
/// collected (`wire::stamped`). Panics become `WAYFARER_INTERNAL_ERROR`.
///
/// # Safety
/// `out` is null or valid for one pointer write.
unsafe fn respond<T: Serialize>(
    out: *mut *mut c_char,
    body: impl FnOnce(&mut Vec<Warning>) -> Result<T, Failure>,
) -> i32 {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let mut warnings = Vec::new();
        // Serialized once, straight from the engine's types.
        body(&mut warnings).and_then(|value| {
            serde_json::to_string(&wire::stamped(&value, &warnings)).map_err(|error| {
                Failure::new(WAYFARER_INTERNAL_ERROR, "internal", error.to_string())
            })
        })
    }));
    let (status, text) = match outcome {
        Ok(Ok(text)) => (WAYFARER_OK, text),
        Ok(Err(failure)) => (failure.status, failure.error.to_string()),
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(|text| text.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            (
                WAYFARER_INTERNAL_ERROR,
                json!({ "code": "internal", "message": message }).to_string(),
            )
        }
    };
    if !out.is_null() {
        // JSON escapes control characters, so the text holds no NUL.
        let text = CString::new(text).expect("JSON has no NUL");
        // SAFETY: the caller passes a writable pointer or null (checked above).
        unsafe { *out = text.into_raw() };
    }
    status
}

/// # Safety
/// `text` is null or a NUL-terminated string.
unsafe fn read_str<'a>(text: *const c_char, what: &str) -> Result<&'a str, Failure> {
    if text.is_null() {
        return Err(Failure::invalid(format!("{what} is null")));
    }
    // SAFETY: non-null and NUL-terminated per the contract.
    unsafe { CStr::from_ptr(text) }
        .to_str()
        .map_err(|_| Failure::invalid(format!("{what} is not UTF-8")))
}

/// A path passed as a NUL-terminated UTF-16 string (`wchar_t` on Windows).
/// Any sequence of units is a valid Windows path, unpaired surrogates too.
///
/// # Safety
/// `text` is null or a NUL-terminated UTF-16 string.
#[cfg(windows)]
unsafe fn read_wide_path(text: *const u16, what: &str) -> Result<std::path::PathBuf, Failure> {
    use std::os::windows::ffi::OsStringExt;
    if text.is_null() {
        return Err(Failure::invalid(format!("{what} is null")));
    }
    let mut len = 0;
    // SAFETY: NUL-terminated per the contract, so every unit up to the NUL
    // is readable.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units before the NUL, read above.
    let units = unsafe { std::slice::from_raw_parts(text, len) };
    Ok(std::ffi::OsString::from_wide(units).into())
}

/// Reads request JSON through the wire layer (`wire::from_str`): checks
/// its `apiVersion` and adds the warnings it draws to `warnings`.
///
/// # Safety
/// `text` is null or a NUL-terminated string.
unsafe fn read_json<T: DeserializeOwned>(
    text: *const c_char,
    what: &str,
    warnings: &mut Vec<Warning>,
) -> Result<T, Failure> {
    let text = unsafe { read_str(text, what) }?;
    let parsed = wire::from_str(text).map_err(|error| Failure::wire(what, error))?;
    warnings.extend(parsed.warnings);
    Ok(parsed.request)
}

/// [`read_json`] for a route request, whose overlay-set fields sit beside
/// the route's own (`RouteWorkflowRequest::from_wire`).
///
/// # Safety
/// `text` is null or a NUL-terminated string.
unsafe fn read_route_json(
    text: *const c_char,
    warnings: &mut Vec<Warning>,
) -> Result<RouteWorkflowRequest, Failure> {
    unsafe { read_json_with(text, warnings, RouteWorkflowRequest::from_wire) }
}

/// [`read_json`] for a request type that reads its own parts from the wire
/// (a route, scenario or criticality request with overlay sets beside the
/// engine request's fields).
///
/// # Safety
/// `text` is null or a NUL-terminated string.
unsafe fn read_json_with<T>(
    text: *const c_char,
    warnings: &mut Vec<Warning>,
    parse: impl FnOnce(&str) -> Result<wire::Parsed<T>, wire::WireError>,
) -> Result<T, Failure> {
    let text = unsafe { read_str(text, "request") }?;
    let parsed = parse(text).map_err(|error| Failure::wire("request", error))?;
    warnings.extend(parsed.warnings);
    Ok(parsed.request)
}

/// # Safety
/// `package` is null or a handle from `wayfarer_open` not yet closed.
unsafe fn engine<'a>(package: *const WayfarerPackage) -> Result<&'a RoutingEngine, Failure> {
    if package.is_null() {
        return Err(Failure::invalid("package is null"));
    }
    // SAFETY: a live handle per the contract.
    Ok(unsafe { &(*package).engine })
}

/// The cancellation of `cancel`, or none for null.
///
/// # Safety
/// `cancel` is null or a live token from `wayfarer_cancel_token_new`.
unsafe fn cancellation(cancel: *const WayfarerCancelToken) -> RouteCancellation {
    if cancel.is_null() {
        RouteCancellation::default()
    } else {
        // SAFETY: a live token per the contract.
        unsafe { (*cancel).cancellation.clone() }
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

/// The version of this C ABI ([`WAYFARER_ABI_VERSION`]).
#[unsafe(no_mangle)]
pub extern "C" fn wayfarer_abi_version() -> u32 {
    WAYFARER_ABI_VERSION
}

/// The library's versions as JSON: crate version, ABI version, the package
/// formats it reads, its costing model, and the languages of guidance text
/// (`guidanceLanguages`: `tag`, `name`, `englishName`; a route request's
/// `options.language` takes the tag). The caller frees the string.
#[unsafe(no_mangle)]
pub extern "C" fn wayfarer_versions() -> *mut c_char {
    let value = json!({
        "library": env!("CARGO_PKG_VERSION"),
        "abi": WAYFARER_ABI_VERSION,
        // The JSON wire version requests may send and results carry.
        "apiVersion": wire::API_VERSION,
        "readableFormats": [
            wayfarer_package::format::MIN_READ_FORMAT_VERSION,
            wayfarer::ROUTING_PACKAGE_FORMAT_VERSION,
        ],
        "costingModel": wayfarer_costing::COSTING_MODEL_VERSION,
        // Whether this build has the wayfarer_compile_* calls.
        "compiler": cfg!(feature = "compiler"),
        // Whether this build has the wayfarer_sar_* calls.
        "sar": cfg!(feature = "sar"),
        "guidanceLanguages": wayfarer::guidance_languages(),
    });
    CString::new(value.to_string())
        .expect("JSON has no NUL")
        .into_raw()
}

/// Opens the routing package at `path` (UTF-8). `options_json` is null or
/// `{"memoryProfile": "desktop" | "mobile", "warmUp": bool, "validation":
/// "full" | {"trusted": "<token>"}, "memoryBudgetBytes": number,
/// "matrixPreparationBytes": number}`. On success `*package` is the new
/// handle and `*out_json` (if `out_json` is not null) the package info.
///
/// `"validation": {"trusted": token}` with the `trustToken` of a
/// `wayfarer_verify` of the same file skips the checks the verify ran: the
/// open reads the header, the section table and the cell directory, not the
/// whole file. A token that no longer matches (the file changed, or another
/// library version verified it) opens with every check. The info's
/// `"validation"` says which checks ran: `"full"` or `"trusted"`.
///
/// With `"warmUp": true` the call returns at once and a thread of the
/// library's builds what a first drive needs (the CCH potentials, the drive
/// cost column, a search state) and faults the file in: about 0.3 s on a
/// regional package, the time the first route would otherwise take. A
/// request that comes earlier waits only for the part it needs that is
/// still being built. The thread holds the package until it ends, so a
/// `wayfarer_close` during it frees the package only then.
///
/// On Windows a C program's `argv` and the Win32 "A" functions use the ANSI
/// code page, not UTF-8: convert with `WideCharToMultiByte(CP_UTF8, ...)`,
/// or pass the UTF-16 path to `wayfarer_open_w`.
///
/// # Safety
/// `path` and `options_json` are null or NUL-terminated strings; `package` is
/// valid for one pointer write; `out_json` is null or valid for one write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_open(
    path: *const c_char,
    options_json: *const c_char,
    package: *mut *mut WayfarerPackage,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let path = read_str(path, "path")?;
            open_package(Path::new(path), options_json, package, warnings)
        })
    }
}

/// [`wayfarer_open`] with the path as a NUL-terminated UTF-16 string
/// (`const wchar_t *`), as Windows hands it to `wmain` and the Win32 "W"
/// functions. Windows only.
///
/// # Safety
/// `path` is null or a NUL-terminated UTF-16 string; otherwise as
/// [`wayfarer_open`].
#[cfg(windows)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_open_w(
    path: *const u16,
    options_json: *const c_char,
    package: *mut *mut WayfarerPackage,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let path = read_wide_path(path, "path")?;
            open_package(&path, options_json, package, warnings)
        })
    }
}

/// The body of [`wayfarer_open`] once the path is read.
///
/// # Safety
/// As [`wayfarer_open`].
unsafe fn open_package(
    path: &Path,
    options_json: *const c_char,
    package: *mut *mut WayfarerPackage,
    warnings: &mut Vec<Warning>,
) -> Result<Value, Failure> {
    if package.is_null() {
        return Err(Failure::invalid("package out-pointer is null"));
    }
    let options: OpenOptions = if options_json.is_null() {
        OpenOptions::default()
    } else {
        unsafe { read_json(options_json, "options", warnings) }?
    };
    let opened =
        RoutingPackage::open_with(path, options.memory_profile, &options.validation.into())
            .map_err(Failure::package)?;
    if let Some(budget) = options.memory_budget_bytes {
        opened.set_memory_budget(Some(usize::try_from(budget).unwrap_or(usize::MAX)));
    }
    if let Some(limit) = options.matrix_preparation_bytes {
        opened.set_matrix_preparation_limit(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    let info = package_info(&opened);
    let opened = Arc::new(opened);
    if options.warm_up {
        // Dropping the handle lets the warm-up run on to its end.
        let _ = opened.warm_up_in_background();
    }
    let handle = Box::new(WayfarerPackage {
        engine: RoutingEngine::from_package(opened),
    });
    // SAFETY: checked non-null; valid for one write per the contract.
    unsafe { *package = Box::into_raw(handle) };
    Ok(info)
}

/// Closes a package handle. Null is ignored.
///
/// # Safety
/// `package` is null or a handle from `wayfarer_open`, with no call on
/// it in flight; it is closed exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_close(package: *mut WayfarerPackage) {
    if !package.is_null() {
        // SAFETY: an owned handle per the contract.
        drop(unsafe { Box::from_raw(package) });
    }
}

/// The package's info (format and costing versions, counts, dataset hash,
/// quality) as JSON.
///
/// # Safety
/// `package` is a live handle; `out_json` is null or valid for one write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_info(
    package: *const WayfarerPackage,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe { respond(out_json, |_| Ok(package_info(engine(package)?.package()))) }
}

/// Checks a package file end to end (every section against its checksum).
/// On success `*out_json` holds the dataset hash, length and sections, and
/// the `trustToken` for `wayfarer_open`'s `"validation"` option (null when
/// the file changed during the check).
/// `path` is UTF-8, as for [`wayfarer_open`].
///
/// # Safety
/// `path` is null or a NUL-terminated string; `out_json` is null or valid for
/// one write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_verify(path: *const c_char, out_json: *mut *mut c_char) -> i32 {
    unsafe {
        respond(out_json, |_| {
            let path = read_str(path, "path")?;
            verify_package(Path::new(path))
        })
    }
}

/// [`wayfarer_verify`] with the path as a NUL-terminated UTF-16 string
/// (`const wchar_t *`). Windows only.
///
/// # Safety
/// `path` is null or a NUL-terminated UTF-16 string; `out_json` is null or
/// valid for one write.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_verify_w(path: *const u16, out_json: *mut *mut c_char) -> i32 {
    unsafe {
        respond(out_json, |_| {
            let path = read_wide_path(path, "path")?;
            verify_package(&path)
        })
    }
}

fn verify_package(path: &Path) -> Result<Value, Failure> {
    let verification = RoutingPackage::verify(path).map_err(Failure::package)?;
    Ok(json!({
        "datasetHash": verification.dataset_hash,
        "contentHash": verification.content_hash,
        "byteLen": verification.byte_len,
        "trustToken": verification.trust_token,
        "sections": verification.sections.iter().map(|section| json!({
            "name": section.name,
            "byteLen": section.byte_len,
            "blake3": section.blake3_hex,
        })).collect::<Vec<_>>(),
    }))
}

/// Routes `request_json`: a `RouteRequest` (two or more locations, legs,
/// overlays) with optional `overlaySets` and `mobility`. On success
/// `*out_json` is the route (a `RouteResult` with the package's id and
/// revision); on a failed leg, an error with its `segmentIndex` and the
/// search's diagnostics.
///
/// # Safety
/// `package` is a live handle; `request_json` is null or a NUL-terminated
/// string; `out_json` is null or valid for one write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_route(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe { wayfarer_route_with_cancel(package, request_json, ptr::null(), out_json) }
}

/// [`wayfarer_route`], stopped by `cancel` (null: never) with
/// [`WAYFARER_CANCELLED`].
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_route_with_cancel(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request = read_route_json(request_json, warnings)?;
            request.route.options.cancellation = cancellation(cancel);
            let package = engine.package();
            let source = RouteWorkflowSourceContext {
                source_id: RoutingSourceId::new(package.graph_id())
                    .or_else(|_| RoutingSourceId::new("package"))
                    .expect("a valid source id"),
                revision: package.dataset_hash().to_string(),
                cache_hit: false,
            };
            compile_route_workflow(engine, source, request).map_err(Failure::workflow)
        })
    }
}

/// Answers `request_json` (a `RouteMatrixRequest`). Unreachable cells are
/// reported per cell in the `RouteMatrixResult`, not as an error; a request
/// beyond the limits (more than 1,000,000 cells, invalid coordinates or
/// options) fails with `request_too_large` or `invalid_request`.
///
/// # Safety
/// As for [`wayfarer_route`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_matrix(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe { wayfarer_matrix_with_cancel(package, request_json, ptr::null(), out_json) }
}

/// [`wayfarer_matrix`], stopped by `cancel` (null: never): a
/// cancelled matrix is an error with [`WAYFARER_CANCELLED`], not a
/// result of failed cells.
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_matrix_with_cancel(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request: RouteMatrixRequest = read_json(request_json, "request", warnings)?;
            request.validate().map_err(|error| Failure::route(&error))?;
            request.options.cancellation = cancellation(cancel);
            let matrix = engine.matrix(request);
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
        })
    }
}

/// Answers `request_json` (a `RouteIsochroneRequest`) with a
/// `RouteIsochroneResult`.
///
/// # Safety
/// As for [`wayfarer_route`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_isochrone(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe { wayfarer_isochrone_with_cancel(package, request_json, ptr::null(), out_json) }
}

/// [`wayfarer_isochrone`], stopped by `cancel` (null: never) with
/// [`WAYFARER_CANCELLED`].
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_isochrone_with_cancel(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request: RouteIsochroneRequest = read_json(request_json, "request", warnings)?;
            request.options.cancellation = cancellation(cancel);
            engine
                .isochrone(request)
                .map_err(|error| Failure::route(&error))
        })
    }
}

/// Answers `request_json` (a `RouteAreaIsochroneRequest`: an isochrone whose
/// origin is a polygon) with a `RouteAreaIsochroneResult`. An area no road
/// of the profile enters fails with code `no_candidate`.
///
/// # Safety
/// As for [`wayfarer_route`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_area_isochrone(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe { wayfarer_area_isochrone_with_cancel(package, request_json, ptr::null(), out_json) }
}

/// [`wayfarer_area_isochrone`], stopped by `cancel` (null: never) with
/// [`WAYFARER_CANCELLED`].
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_area_isochrone_with_cancel(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request: RouteAreaIsochroneRequest =
                read_json(request_json, "request", warnings)?;
            request.options.cancellation = cancellation(cancel);
            engine
                .area_isochrone(request)
                .map_err(|error| Failure::route(&error))
        })
    }
}

/// Matches `request_json` (`{"samples": [NavigationPositionSample],
/// "profile", "options": MapMatchOptions}`) to the road network with a
/// `MapMatchResult`. A trace with no matchable sample fails with code
/// `no_match`. `cancel` is checked before the match starts.
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_map_match(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request: MapMatchRequest = read_json(request_json, "request", warnings)?;
            if request.samples.is_empty() {
                return Err(Failure::invalid("request: samples is empty"));
            }
            request.cancellation = cancellation(cancel);
            engine
                .map_match(request)
                .map_err(|error| Failure::route(&error))
        })
    }
}

/// Answers `request_json` (a `NearestRequest`: `{"source", "targets", "k",
/// "profile", "direction", "options"}`) with a `NearestResult`: the `k`
/// targets cheapest to travel to from the source (`"direction":
/// "to_source"`: from which to travel to it), cheapest first, as the
/// cheapest reachable cells of the matrix between the source and every
/// target. A request beyond [`NearestRequest::validate`]'s limits fails with
/// `request_too_large` or `invalid_request`, a source off the network with
/// `no_candidate`, and a cancelled one with [`WAYFARER_CANCELLED`].
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_nearest(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request: NearestRequest = read_json(request_json, "request", warnings)?;
            request.options.cancellation = cancellation(cancel);
            engine
                .nearest(request)
                .map_err(|error| Failure::route(&error))
        })
    }
}

/// Answers `request_json` (an `OptimizeTripRequest`: `{"stops",
/// "profile", "start", "end", "metric", "options"}`) with an
/// `OptimizeTripResult`: the order to visit the stops in that costs least
/// over the matrix between them (exact, ties to the smallest order), with
/// each leg's cell. A request beyond [`OptimizeTripRequest::validate`]'s
/// limits fails with `request_too_large` or `invalid_request`, a stop off
/// the network with `no_candidate`, one with no order whose every leg is
/// reachable with `disconnected` or `no_path`, and a cancelled one with
/// [`WAYFARER_CANCELLED`].
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_optimize_trip(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request: OptimizeTripRequest = read_json(request_json, "request", warnings)?;
            request.options.cancellation = cancellation(cancel);
            engine
                .optimize_trip(request)
                .map_err(|error| Failure::route(&error))
        })
    }
}

/// Snaps `request_json` (a `SnapRequest`: `{"point", "profile",
/// "maxDistanceM", "candidateLimit", "options"}`) onto the roads its profile
/// may use. `*out_json` is the `SnapResult`, best candidate first (no
/// candidate is not an error; a request beyond
/// [`SnapRequest::validate`]'s limits is).
///
/// # Safety
/// As for [`wayfarer_route`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_snap(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let request: SnapRequest = read_json(request_json, "request", warnings)?;
            request.validate().map_err(|error| Failure::route(&error))?;
            Ok(engine.snap(request))
        })
    }
}

/// Projects `request_json` (a `ProjectRequest`: `{"geometryKind": "point" |
/// "line" | "polygon", "points", "projectionDistanceM"}`) onto the
/// package's edges, as a route overlay with that geometry would be.
/// `*out_json` is the `RouteOverlayGeometryProjection`: the edge ids, the
/// partial ranges and how they were found. The limits are a route overlay's
/// ([`ProjectRequest::validate`]).
///
/// # Safety
/// As for [`wayfarer_route`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_project(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let request: ProjectRequest = read_json(request_json, "request", warnings)?;
            if request.points.is_empty() || request.points.len() > limits::MAX_ROUTE_OVERLAY_POINTS
            {
                return Err(Failure::invalid("request: points"));
            }
            request.validate().map_err(|error| Failure::route(&error))?;
            Ok(engine.project(&request))
        })
    }
}

/// Compares a base query with and without a hazard scenario:
/// `request_json` is a `ScenarioRequest` with optional `overlaySets`
/// (`{"base": {"matrix" | "nearest" | "isochrone": ...}, "overlays",
/// "overlaySets", "pointsOfInterest", "onlyChanged", "minChangeS"}`; see
/// `schema/scenario-request.json`). `*out_json` is the `ScenarioResult`
/// (`{"kind", "overlayCount", "overlayEdgeCount", "minChangeS", "matrix" |
/// "nearest" | "isochrone", "overlaySets"}`): per cell or place the travel
/// before and after with a status (`unchanged`, `slower`, `faster`,
/// `cut_off`, `reconnected`, `unreachable`), or per isochrone contour the
/// edges and area lost and gained. `cancel` (null: never) stops it with
/// [`WAYFARER_CANCELLED`].
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_scenario(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request =
                read_json_with(request_json, warnings, ScenarioWorkflowRequest::from_wire)?;
            request.scenario.cancellation = cancellation(cancel);
            wayfarer_service::compare_scenario(engine, request).map_err(Failure::hazard)
        })
    }
}

/// Ranks road segments by what closing each costs a set of trips:
/// `request_json` is a `CriticalityRequest` with optional `overlaySets`
/// (`{"origins", "destinations"}` or `{"places", "facilities"}`,
/// `"profile"`, `"candidates": {"edges", "osmWayIds", "geometries",
/// "auto"}`, `"timeBudgetMs"`, `"limit"`, ...; see
/// `schema/criticality-request.json`). `*out_json` is the
/// `CriticalityResult` (`{"candidates": [{"rank", "candidateIndex",
/// "edgeIds", "geometry", "cutOffPairCount", "totalExtraS", "worstExtraS",
/// ...}], "evaluatedCandidateCount", "complete", "stopped", ...}`). The time
/// budget or `cancel` (null: never) stops the scan with a partial result
/// (`"complete": false`), not an error; only a baseline they stop fails,
/// with [`WAYFARER_CANCELLED`].
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_criticality(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request = read_json_with(
                request_json,
                warnings,
                CriticalityWorkflowRequest::from_wire,
            )?;
            request.criticality.cancellation = cancellation(cancel);
            wayfarer_service::scan_criticality(engine, request).map_err(Failure::hazard)
        })
    }
}

/// Writes the package's network as GIS layers to a file:
/// `request_json` is a `NetworkExportFileRequest` (`{"path", "layers",
/// "profiles", "bbox", "format", "costing"}`; see `wayfarer::network`).
/// Several layers go to `path` with `-<layer>` added to its name each.
/// Features are streamed to the file, so a country exports in bounded
/// memory; a cancelled or failed export leaves no file under its name.
/// `*out_json` is the `NetworkExportSummary` (`{"format", "profiles",
/// "layers": [{"layer", "path", "featureCount"}], "connectivity",
/// "elapsedMs"}`). A file that can't be written fails with `io`.
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_export_network(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut request: NetworkExportFileRequest =
                read_json(request_json, "request", warnings)?;
            if request.path.is_empty() {
                return Err(Failure::invalid("request: path"));
            }
            request.request.cancellation = cancellation(cancel);
            engine
                .export_network_to_path(&request.request, Path::new(&request.path))
                .map_err(|error| match error {
                    NetworkExportError::Request(error) => Failure::route(&error),
                    error @ NetworkExportError::Io { .. } => {
                        Failure::new(WAYFARER_INVALID_ARGUMENT, "io", error.to_string())
                    }
                })
        })
    }
}

/// What [`wayfarer_travel_time_raster`] reads: a travel-time raster request
/// and the GeoTIFF to write it to.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TravelTimeRasterFileRequest {
    #[serde(flatten)]
    request: TravelTimeRasterRequest,
    /// The GeoTIFF to write.
    #[serde(default)]
    path: String,
    /// Deflate the cells (default true).
    #[serde(default = "default_true")]
    compress: bool,
}

fn default_true() -> bool {
    true
}

/// The summary of a raster written to `path`: the engine's summary with the
/// file's path and size.
#[derive(Serialize)]
struct TravelTimeRasterFileSummary {
    #[serde(flatten)]
    summary: TravelTimeRasterSummary,
    output: String,
    bytes: u64,
}

/// Writes a travel-time raster to a GeoTIFF: `request_json` is a
/// `TravelTimeRasterRequest` (`{"facilities", "profile", "maxTimeS",
/// "grid": {"bbox", "cellArcSeconds"}, "bands", "timeUnit", "direction",
/// "offRoad", "options", "overlays", "departureAtMs"}`;
/// see `wayfarer::raster`) with `"path"`, the file to write, and
/// `"compress"` (Deflate, default true). The file is written beside `path`
/// and renamed into place, so a failed or cancelled raster leaves no file
/// under its name. `*out_json` is the `TravelTimeRasterSummary` with
/// `"output"` (the path) and `"bytes"`. A file that can't be written fails
/// with `io`.
///
/// # Safety
/// As for [`wayfarer_route`]; `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_travel_time_raster(
    package: *const WayfarerPackage,
    request_json: *const c_char,
    cancel: *const WayfarerCancelToken,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            let engine = engine(package)?;
            let mut file: TravelTimeRasterFileRequest =
                read_json(request_json, "request", warnings)?;
            if file.path.is_empty() {
                return Err(Failure::invalid("request: path"));
            }
            file.request.options.cancellation = cancellation(cancel);
            let path = Path::new(&file.path);
            let io = |error: std::io::Error| {
                Failure::new(
                    WAYFARER_INVALID_ARGUMENT,
                    "io",
                    format!("{}: {error}", path.display()),
                )
            };
            let (partial, handle) =
                wayfarer_package::temp_file::create_beside(path, "partial").map_err(io)?;
            let compression = if file.compress {
                GeoTiffCompression::Deflate
            } else {
                GeoTiffCompression::None
            };
            let mut writer =
                GeoTiffWriter::new(std::io::BufWriter::new(handle)).with_compression(compression);
            let result = engine.travel_time_raster(file.request, &mut writer);
            drop(writer);
            let summary = match result {
                Ok(summary) => summary,
                Err(error) => {
                    let _ = std::fs::remove_file(&partial);
                    return Err(match error {
                        RasterError::Route(error) => Failure::route(&error),
                        RasterError::Output(error) => io(error),
                        error @ RasterError::Terrain(_) => Failure::invalid(error.to_string()),
                    });
                }
            };
            if let Err(error) = std::fs::rename(&partial, path) {
                let _ = std::fs::remove_file(&partial);
                return Err(io(error));
            }
            let bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
            Ok(TravelTimeRasterFileSummary {
                summary,
                output: file.path.clone(),
                bytes,
            })
        })
    }
}

/// A new cancel token. With a non-zero `timeout_ms` it also stops requests
/// once that many milliseconds have passed from now (`deadline_exceeded`;
/// a timeout beyond the clock's range never passes). Free it with
/// [`wayfarer_cancel_token_free`].
#[unsafe(no_mangle)]
pub extern "C" fn wayfarer_cancel_token_new(timeout_ms: u64) -> *mut WayfarerCancelToken {
    let token = CancelToken::new();
    let mut cancellation = RouteCancellation::default().with_token(token.clone());
    if timeout_ms != 0 {
        cancellation = cancellation.with_timeout(Duration::from_millis(timeout_ms));
    }
    Box::into_raw(Box::new(WayfarerCancelToken {
        token,
        cancellation,
    }))
}

/// Cancels `cancel`: every request using it stops with
/// [`WAYFARER_CANCELLED`], and later ones fail at once. Callable from
/// any thread, any number of times; null is ignored.
///
/// # Safety
/// `cancel` is null or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_cancel_token_cancel(cancel: *const WayfarerCancelToken) {
    if !cancel.is_null() {
        // SAFETY: a live token per the contract.
        unsafe { (*cancel).token.cancel() };
    }
}

/// Frees a cancel token. Null is ignored.
///
/// # Safety
/// `cancel` is null or a token from [`wayfarer_cancel_token_new`],
/// with no call using it in flight; it is freed exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_cancel_token_free(cancel: *mut WayfarerCancelToken) {
    if !cancel.is_null() {
        // SAFETY: an owned token per the contract.
        drop(unsafe { Box::from_raw(cancel) });
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NavigationRouteSource {
    route: Option<RouteResult>,
    input: Option<RouteNavigationInput>,
}

/// Prepares a route for navigation progress from `route_json`: either
/// `{"route": LegResult}` (as `wayfarer_route` returns it) or
/// `{"input": RouteNavigationInput}`. On success `*route` is the new handle
/// and `*out_json` (if not null) `{"geometryPointCount", "maneuverCount"}`.
/// Free the handle with [`wayfarer_navigation_route_free`].
///
/// # Safety
/// `route_json` is null or a NUL-terminated string; `route` is valid for one
/// pointer write; `out_json` is null or valid for one write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_navigation_route_new(
    route_json: *const c_char,
    route: *mut *mut WayfarerNavigationRoute,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            if route.is_null() {
                return Err(Failure::invalid("route out-pointer is null"));
            }
            let source: NavigationRouteSource = read_json(route_json, "route", warnings)?;
            // A route result passed back is open: keys it has that the
            // engine does not read (its `apiVersion`, the workflow's) are
            // no mistake.
            warnings.retain(|warning| !warning.path.starts_with("route."));
            let input = match source {
                NavigationRouteSource {
                    route: Some(result),
                    input: None,
                } => RouteNavigationInput::from_route(&result),
                NavigationRouteSource {
                    route: None,
                    input: Some(input),
                } => input,
                _ => {
                    return Err(Failure::invalid(
                        "route: give exactly one of route and input",
                    ));
                }
            };
            let input: &'static RouteNavigationInput = Box::leak(Box::new(input));
            let owned = NonNull::from(input);
            let prepared = match PreparedNavigationRoute::new(input) {
                Ok(prepared) => prepared,
                Err(message) => {
                    // SAFETY: leaked above and borrowed by nothing any more.
                    drop(Box::from_raw(owned.as_ptr()));
                    return Err(Failure::invalid(format!("route: {message}")));
                }
            };
            let info = json!({
                "geometryPointCount": prepared.geometry().len(),
                "maneuverCount": input.maneuvers.len(),
            });
            // SAFETY: checked non-null; valid for one write per the contract.
            *route = Box::into_raw(Box::new(WayfarerNavigationRoute {
                prepared: ManuallyDrop::new(prepared),
                input: owned,
            }));
            Ok(info)
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NavigationProgressRequest {
    sample: NavigationPositionSample,
    #[serde(default)]
    previous: Option<RouteNavigationProgress>,
    #[serde(default)]
    options: RouteNavigationProgressOptions,
}

/// Progress along a prepared route for `request_json`: `{"sample":
/// NavigationPositionSample, "previous": RouteNavigationProgress (the last
/// result on this route, or omitted), "options":
/// RouteNavigationProgressOptions}`. On success `*out_json` is the
/// `RouteNavigationProgress`. The handle keeps no state between samples: pass
/// the previous result back.
///
/// # Safety
/// `route` is a live handle; `request_json` is null or a NUL-terminated
/// string; `out_json` is null or valid for one write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_navigation_progress(
    route: *const WayfarerNavigationRoute,
    request_json: *const c_char,
    out_json: *mut *mut c_char,
) -> i32 {
    unsafe {
        respond(out_json, |warnings| {
            if route.is_null() {
                return Err(Failure::invalid("route is null"));
            }
            let request: NavigationProgressRequest = read_json(request_json, "request", warnings)?;
            // The previous progress is a result passed back: it is open.
            warnings.retain(|warning| !warning.path.starts_with("previous."));
            // SAFETY: a live handle per the contract.
            (*route)
                .prepared
                .progress(request.sample, request.previous.as_ref(), &request.options)
                .map_err(|message| Failure::invalid(format!("request: {message}")))
        })
    }
}

/// Frees a prepared navigation route. Null is ignored.
///
/// # Safety
/// `route` is null or a handle from [`wayfarer_navigation_route_new`],
/// with no call on it in flight; it is freed exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_navigation_route_free(route: *mut WayfarerNavigationRoute) {
    if !route.is_null() {
        // SAFETY: an owned handle per the contract.
        drop(unsafe { Box::from_raw(route) });
    }
}

/// Frees a string the library returned. Null is ignored.
///
/// # Safety
/// `text` is null or a string from this library, freed exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wayfarer_string_free(text: *mut c_char) {
    if !text.is_null() {
        // SAFETY: allocated by `CString::into_raw` in this library.
        drop(unsafe { CString::from_raw(text) });
    }
}
