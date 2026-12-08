//! Requests in and results out, as JSON text.
//!
//! Every call reads its request and writes its result through [`answer`]:
//! the request through `wayfarer::wire` (an optional `apiVersion`; unknown
//! keys, aliases and deprecated values draw warnings) and the result
//! stamped with `apiVersion` and those warnings (`wire::stamped`), as the
//! C library does. [`respond`] writes the module's own values unstamped.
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
use wayfarer::wire::{self, WireError};

use crate::error::Failure;

/// Answers a request with `body`: the request a JavaScript object (as
/// `JSON.stringify` writes it) or a JSON string, read through the wire
/// layer, and the result stamped with `apiVersion` and its warnings.
pub(crate) fn answer<R: DeserializeOwned, T: Serialize>(
    request: &JsValue,
    body: impl FnOnce(R) -> Result<T, Failure>,
) -> Result<JsValue, JsValue> {
    answer_with(request, wire::from_str, body)
}

/// [`answer`] with another `wire` reader (a route request's overlay-set
/// fields sit beside the route's own).
pub(crate) fn answer_with<R, T: Serialize>(
    request: &JsValue,
    parse: impl FnOnce(&str) -> Result<wire::Parsed<R>, WireError>,
    body: impl FnOnce(R) -> Result<T, Failure>,
) -> Result<JsValue, JsValue> {
    let text = (|| {
        let text = json_text(request, "request")?;
        let parsed = parse(&text).map_err(|error| Failure::wire("request", error))?;
        let result = body(parsed.request)?;
        serde_json::to_string(&wire::stamped(&result, &parsed.warnings))
            .map_err(|error| Failure::internal(error.to_string()))
    })()?;
    js_sys::JSON::parse(&text).map_err(|_| Failure::internal("result is not JSON").into())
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

/// One of the module's own values (not a request's result) as a
/// JavaScript object, or the failure as an exception.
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
