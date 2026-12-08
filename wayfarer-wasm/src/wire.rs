//! Requests in and results out, as JSON text.
//!
//! Every request goes through [`parse_request`] and every result through
//! [`respond`], so a change to the wire (an `apiVersion` field, warnings on
//! results) is made here once for every call: once the engine has
//! `wayfarer::wire`, [`parse_request`] reads with `wire::from_str` and
//! [`respond`] stamps `apiVersion` and the request's warnings with
//! `wire::stamped`.
//!
//! Why JSON text and not `serde-wasm-bindgen`: the engine's types are
//! serialized by one `serde_json` code path in every binding (C ABI, CLI,
//! service), which is what the schemas in `schema/` describe; numbers,
//! maps, flattened and defaulted fields come out the same here. Building a
//! JavaScript object from JSON text with `JSON.parse` is fast (a route's
//! geometry is one long array of numbers), and it keeps a second serializer
//! out of the module.

use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::JsValue;

use crate::error::Failure;

/// Reads a request: a JavaScript object (as `JSON.stringify` writes it) or
/// a JSON string.
pub(crate) fn parse_request<T: DeserializeOwned>(request: &JsValue) -> Result<T, Failure> {
    let text = json_text(request, "request")?;
    serde_json::from_str(&text).map_err(|error| Failure::invalid(format!("request: {error}")))
}

/// Reads optional options: absent (`undefined` or `null`) is the default.
pub(crate) fn parse_options<T: DeserializeOwned + Default>(
    options: Option<JsValue>,
) -> Result<T, Failure> {
    match options {
        Some(options) if !options.is_undefined() && !options.is_null() => {
            let text = json_text(&options, "options")?;
            serde_json::from_str(&text)
                .map_err(|error| Failure::invalid(format!("options: {error}")))
        }
        _ => Ok(T::default()),
    }
}

/// A result as a JavaScript object, or the failure as an exception.
pub(crate) fn respond<T: Serialize>(result: Result<T, Failure>) -> Result<JsValue, JsValue> {
    let value = result?;
    let text =
        serde_json::to_string(&value).map_err(|error| Failure::internal(error.to_string()))?;
    js_sys::JSON::parse(&text).map_err(|_| Failure::internal("result is not JSON").into())
}

fn json_text(value: &JsValue, what: &str) -> Result<String, Failure> {
    if let Some(text) = value.as_string() {
        return Ok(text);
    }
    if value.is_undefined() || value.is_null() {
        return Err(Failure::invalid(format!("{what} is missing")));
    }
    js_sys::JSON::stringify(value)
        .ok()
        .and_then(|text| text.as_string())
        .ok_or_else(|| Failure::invalid(format!("{what} is not a JSON object")))
}
