//! Errors as the C ABI reports them (`{"code", "message", ...}`), thrown as
//! JavaScript `Error`s carrying the same fields.

use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue};
use wayfarer::wire::{self, WireError};
use wayfarer::{RouteError, RoutingPackageError};
use wayfarer_service::RouteWorkflowError;

/// A failed call: the error object the C ABI would return.
pub(crate) struct Failure {
    error: Value,
}

impl Failure {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            error: json!({ "code": code, "message": message.into() }),
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_argument", message)
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new("internal", message)
    }

    /// The C ABI's codes for package errors.
    pub(crate) fn package(error: RoutingPackageError) -> Self {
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
        Self::new(code, error.to_string())
    }

    /// Request JSON that could not be read; `unsupported_api_version` also
    /// names the version this module speaks (`"apiVersion"`).
    pub(crate) fn wire(what: &str, error: WireError) -> Self {
        let mut failure = Self::new(error.code(), format!("{what}: {error}"));
        if let WireError::UnsupportedApiVersion { .. } = error {
            failure.error[wire::API_VERSION_KEY] = json!(wire::API_VERSION);
        }
        failure
    }

    /// The C ABI's codes for route errors (`RouteError::code()`).
    pub(crate) fn route(error: &RouteError) -> Self {
        let mut failure = Self::new(error.code(), error.to_string());
        if let RouteError::SarUnavailable { relaxation } = error {
            failure.error["relaxation"] = json!(relaxation);
        }
        failure
    }

    /// A route workflow's error, with the failed leg's `segmentIndex` and the
    /// search's `diagnostics` as the C ABI adds them.
    pub(crate) fn workflow(error: RouteWorkflowError) -> Self {
        match error {
            RouteWorkflowError::InvalidRequest(_) => Self::invalid(error.to_string()),
            RouteWorkflowError::RequestTooLarge(_) => {
                Self::new("request_too_large", error.to_string())
            }
            RouteWorkflowError::OverlaySet(_) => {
                Self::new("invalid_overlay_set", error.to_string())
            }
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

    /// A JavaScript `Error` named `WayfarerError` with the error object's
    /// fields (`code`, `message`, ...) as its own properties.
    pub(crate) fn into_js(self) -> JsValue {
        let message = self.error["message"].as_str().unwrap_or_default();
        let error = js_sys::Error::new(message);
        error.set_name("WayfarerError");
        if let Value::Object(fields) = &self.error {
            for (key, value) in fields {
                if key == "message" {
                    continue;
                }
                let value = js_sys::JSON::parse(&value.to_string()).unwrap_or(JsValue::NULL);
                let _ = js_sys::Reflect::set(&error, &JsValue::from_str(key), &value);
            }
        }
        error.unchecked_into()
    }
}

impl From<Failure> for JsValue {
    fn from(failure: Failure) -> Self {
        failure.into_js()
    }
}
