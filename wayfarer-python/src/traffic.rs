//! Traffic speeds (`wayfarer::traffic`) in the Python package: reading a
//! document from JSON or CSV, and binding documents to the engine's package
//! once rather than on every request.
//!
//! A request's `trafficSpeeds` is a document; the engine binds it to the
//! package (resolves every rule's selectors to edges) before it searches.
//! The CLI binds `--speeds` once per run. Here each engine keeps the last
//! few documents it bound, so a batch of requests that carry the same
//! document (as `wayfarer.geo` sends them) binds it once.

use std::sync::{Arc, Mutex, PoisonError};

use pyo3::prelude::*;
use serde_json::{Value, json};
use wayfarer::{BoundTrafficSpeeds, RoutingEngine, TrafficSpeeds, TrafficSpeedsRef};

use crate::{Failure, Kind, to_python};

/// How many bound documents an engine keeps.
const KEEP: usize = 4;

/// The documents an engine bound last, most recent first.
#[derive(Default)]
pub(crate) struct TrafficCache {
    bound: Mutex<Vec<Arc<BoundTrafficSpeeds>>>,
}

impl TrafficCache {
    /// `document` bound to `engine`'s package: from the cache when it was
    /// bound already, else bound now and kept.
    pub(crate) fn bind(
        &self,
        engine: &RoutingEngine,
        document: &TrafficSpeeds,
    ) -> Result<Arc<BoundTrafficSpeeds>, wayfarer::TrafficSpeedsError> {
        if let Some(bound) = self.lookup(document) {
            return Ok(bound);
        }
        // Bound outside the lock: two threads may both bind a new document;
        // the second simply replaces the first's entry.
        let bound = Arc::new(engine.bind_traffic_speeds(document.clone())?);
        let mut cache = self.bound.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|kept| kept.document() != document);
        cache.insert(0, bound.clone());
        cache.truncate(KEEP);
        Ok(bound)
    }

    fn lookup(&self, document: &TrafficSpeeds) -> Option<Arc<BoundTrafficSpeeds>> {
        let mut cache = self.bound.lock().unwrap_or_else(PoisonError::into_inner);
        let at = cache.iter().position(|kept| kept.document() == document)?;
        let bound = cache.remove(at);
        cache.insert(0, bound.clone());
        Some(bound)
    }

    /// Replaces a request's unbound `trafficSpeeds` with the bound
    /// document. A document that does not bind is left as it is, for the
    /// engine to refuse with its usual error.
    pub(crate) fn apply(&self, engine: &RoutingEngine, speeds: &mut Option<TrafficSpeedsRef>) {
        let Some(current) = speeds.as_ref() else {
            return;
        };
        if current.bound().is_some() {
            return;
        }
        if let Ok(bound) = self.bind(engine, current.document()) {
            *speeds = Some(TrafficSpeedsRef::from(bound));
        }
    }

    /// Forgets every bound document (the engine was closed).
    pub(crate) fn clear(&self) {
        self.bound
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// A traffic speeds document from its text, as JSON
/// (`schema/traffic-speeds.json`) or as a CSV of rules
/// (`docs/time-of-day.md`); `csv=None` takes CSV unless the text starts
/// with `{`, as the CLI's `--speeds` does for a file of another extension.
/// Returns the document as a dict, ready for a request's `trafficSpeeds`.
#[pyfunction]
#[pyo3(signature = (text, *, csv = None))]
pub(crate) fn traffic_speeds_from_text(
    py: Python<'_>,
    text: &str,
    csv: Option<bool>,
) -> PyResult<Py<PyAny>> {
    let csv = csv.unwrap_or_else(|| !text.trim_start().starts_with('{'));
    let document = if csv {
        TrafficSpeeds::from_csv(text)
    } else {
        TrafficSpeeds::from_json(text)
    }
    .map_err(|error| {
        Failure::new(
            Kind::InvalidRequest,
            "invalid_traffic_speeds",
            error.to_string(),
        )
        .into_py_err(py)
    })?;
    to_python(py, &document)
}

/// What binding a document found, for `Engine.bind_traffic_speeds`.
pub(crate) fn binding_report(bound: &BoundTrafficSpeeds) -> Value {
    json!({
        "packageHash": bound.package_hash(),
        "complete": bound.report().is_complete(),
        "hasTimeBands": bound.document().has_time_bands(),
        "edgeCount": bound.report().edge_count,
        "rules": bound.report().rules,
    })
}

/// A document from a Python value (a dict or JSON text).
pub(crate) fn parse_document(
    value: Value,
) -> Result<(TrafficSpeeds, Vec<wayfarer::wire::Warning>), Failure> {
    let parsed = wayfarer::wire::from_value::<TrafficSpeeds>(value).map_err(|error| {
        Failure::new(
            Kind::InvalidRequest,
            "invalid_traffic_speeds",
            format!("speeds: {error}"),
        )
    })?;
    parsed.request.validate().map_err(|error| {
        Failure::new(
            Kind::InvalidRequest,
            "invalid_traffic_speeds",
            format!("speeds: {error}"),
        )
    })?;
    Ok((parsed.request, parsed.warnings))
}
