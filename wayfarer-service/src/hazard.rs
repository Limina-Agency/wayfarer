//! Hazard scenarios and criticality scans as a host sends them: the
//! engine's [`ScenarioRequest`] and [`CriticalityRequest`] (their fields at
//! the top level of the JSON) plus overlay sets ([`crate::overlay_set`]).
//!
//! A scenario's overlay sets join the scenario: an analyst can share a flood
//! extent or a set of closed bridges as one overlay set file, bound to the
//! package by its dataset hash, and everyone who runs the scenario with it
//! gets the same answer. A criticality scan's overlay sets join its standing
//! conditions (the closures already in place).

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use wayfarer::wire;
use wayfarer::{
    CriticalityRequest, CriticalityResult, RouteError, RoutingEngine, ScenarioRequest,
    ScenarioResult,
};

use crate::MAX_WORKFLOW_OVERLAY_SETS;
use crate::overlay_set::{
    OverlaySetError, RouteOverlaySet, RouteOverlaySetBinding, overlays_from_sets,
};

/// A scenario with overlay sets ([`compare_scenario`]): the engine's request
/// at the top level of the JSON, plus `overlaySets`.
///
/// ```json
/// { "base": { "nearest": { "places": [...], "facilities": [...], "profile": "wheeled" } },
///   "overlays": [ { "geometryKind": "polygon", "points": [...], "policy": "no_go",
///                   "projectionDistanceM": 1 } ],
///   "overlaySets": [ { "format": "wayfarer-overlay-set", ... } ] }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioWorkflowRequest {
    #[serde(flatten)]
    pub scenario: ScenarioRequest,
    /// Overlay sets whose live items join the scenario's overlays: bound
    /// edges where a set is bound to this package, re-projected geometry
    /// otherwise. Sets with one `setId` are merged first. At most 16.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_sets: Vec<RouteOverlaySet>,
}

impl From<ScenarioRequest> for ScenarioWorkflowRequest {
    fn from(scenario: ScenarioRequest) -> Self {
        Self {
            scenario,
            overlay_sets: Vec::new(),
        }
    }
}

impl ScenarioWorkflowRequest {
    /// Reads a scenario from the wire ([`wayfarer::wire`]): checks its
    /// `apiVersion` and reports unknown keys, alias spellings and deprecated
    /// values at every level, the scenario's own fields included (serde's
    /// `flatten`, which plain deserializing uses, hides them).
    pub fn from_wire(text: &str) -> Result<wire::Parsed<Self>, wire::WireError> {
        from_wire_text(text, Self::from_wire_value)
    }

    /// [`Self::from_wire`] on JSON already parsed.
    pub fn from_wire_value(
        value: serde_json::Value,
    ) -> Result<wire::Parsed<Self>, wire::WireError> {
        from_wire_parts(value, |scenario, overlay_sets| Self {
            scenario,
            overlay_sets,
        })
    }

    /// Adds an overlay set to the scenario.
    pub fn with_overlay_set(mut self, set: RouteOverlaySet) -> Self {
        self.overlay_sets.push(set);
        self
    }
}

/// The engine's scenario result (its fields at the top level of the JSON)
/// with how each overlay set reached it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioWorkflowResult {
    #[serde(flatten)]
    pub scenario: ScenarioResult,
    pub overlay_sets: Vec<RouteOverlaySetBinding>,
}

/// A criticality scan with overlay sets ([`scan_criticality`]): the engine's
/// request at the top level of the JSON, plus `overlaySets`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityWorkflowRequest {
    #[serde(flatten)]
    pub criticality: CriticalityRequest,
    /// Overlay sets whose live items join the standing overlays (applied to
    /// the baseline and every candidate's run). At most 16.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_sets: Vec<RouteOverlaySet>,
}

impl From<CriticalityRequest> for CriticalityWorkflowRequest {
    fn from(criticality: CriticalityRequest) -> Self {
        Self {
            criticality,
            overlay_sets: Vec::new(),
        }
    }
}

impl CriticalityWorkflowRequest {
    /// Reads a criticality scan from the wire, as
    /// [`ScenarioWorkflowRequest::from_wire`] reads a scenario.
    pub fn from_wire(text: &str) -> Result<wire::Parsed<Self>, wire::WireError> {
        from_wire_text(text, Self::from_wire_value)
    }

    /// [`Self::from_wire`] on JSON already parsed.
    pub fn from_wire_value(
        value: serde_json::Value,
    ) -> Result<wire::Parsed<Self>, wire::WireError> {
        from_wire_parts(value, |criticality, overlay_sets| Self {
            criticality,
            overlay_sets,
        })
    }

    /// Adds an overlay set to the standing conditions.
    pub fn with_overlay_set(mut self, set: RouteOverlaySet) -> Self {
        self.overlay_sets.push(set);
        self
    }
}

/// The engine's criticality result (its fields at the top level of the
/// JSON) with how each overlay set reached it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityWorkflowResult {
    #[serde(flatten)]
    pub criticality: CriticalityResult,
    pub overlay_sets: Vec<RouteOverlaySetBinding>,
}

/// The JSON key of a hazard request's overlay sets, beside the engine
/// request's own keys.
const OVERLAY_SETS_KEY: &str = "overlaySets";

fn from_wire_text<T>(
    text: &str,
    from_value: impl FnOnce(serde_json::Value) -> Result<wire::Parsed<T>, wire::WireError>,
) -> Result<wire::Parsed<T>, wire::WireError> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| wire::WireError::Invalid(error.to_string()))?;
    from_value(value)
}

/// Reads a hazard request whose `overlaySets` sit beside the engine
/// request's fields: each part through one [`wire::Reader`], so the engine
/// request's keys are checked as a request of its own would be.
fn from_wire_parts<E: DeserializeOwned, T>(
    mut value: serde_json::Value,
    build: impl FnOnce(E, Vec<RouteOverlaySet>) -> T,
) -> Result<wire::Parsed<T>, wire::WireError> {
    wire::take_api_version(&mut value)?;
    let reader = wire::Reader::new();
    let serde_json::Value::Object(mut fields) = value else {
        // Not an object: the plain error says what was expected.
        let request = reader.read::<E>(&value, "")?;
        return Ok(wire::Parsed {
            request: build(request, Vec::new()),
            warnings: reader.into_warnings(),
        });
    };
    let overlay_sets = match fields.remove(OVERLAY_SETS_KEY) {
        Some(sets) => reader.read(&sets, OVERLAY_SETS_KEY)?,
        None => Vec::new(),
    };
    let request = reader.read(&serde_json::Value::Object(fields), "")?;
    Ok(wire::Parsed {
        request: build(request, overlay_sets),
        warnings: reader.into_warnings(),
    })
}

/// Why a scenario or criticality scan failed.
#[derive(Debug, Error, PartialEq)]
pub enum HazardError {
    #[error("request exceeds service bounds: {0}")]
    RequestTooLarge(&'static str),
    #[error("overlay set rejected: {0}")]
    OverlaySet(#[from] OverlaySetError),
    /// The engine refused or failed the request.
    #[error("{0}")]
    Route(#[from] RouteError),
}

/// Compares `request` on `engine`: its overlay sets join the scenario's
/// overlays, then [`RoutingEngine::compare_scenario`] runs it.
pub fn compare_scenario(
    engine: &RoutingEngine,
    request: ScenarioWorkflowRequest,
) -> Result<ScenarioWorkflowResult, HazardError> {
    let ScenarioWorkflowRequest {
        mut scenario,
        overlay_sets,
    } = request;
    let overlay_sets = resolve(engine, overlay_sets, &mut scenario.overlays)?;
    Ok(ScenarioWorkflowResult {
        scenario: engine.compare_scenario(scenario)?,
        overlay_sets,
    })
}

/// Scans `request` on `engine`: its overlay sets join the standing
/// overlays, then [`RoutingEngine::scan_criticality`] runs it.
pub fn scan_criticality(
    engine: &RoutingEngine,
    request: CriticalityWorkflowRequest,
) -> Result<CriticalityWorkflowResult, HazardError> {
    let CriticalityWorkflowRequest {
        mut criticality,
        overlay_sets,
    } = request;
    let overlay_sets = resolve(engine, overlay_sets, &mut criticality.overlays)?;
    Ok(CriticalityWorkflowResult {
        criticality: engine.scan_criticality(criticality)?,
        overlay_sets,
    })
}

/// Adds the sets' overlays to `overlays` and returns their bindings.
fn resolve(
    engine: &RoutingEngine,
    sets: Vec<RouteOverlaySet>,
    overlays: &mut Vec<wayfarer::RouteOverlay>,
) -> Result<Vec<RouteOverlaySetBinding>, HazardError> {
    if sets.len() > MAX_WORKFLOW_OVERLAY_SETS {
        return Err(HazardError::RequestTooLarge("overlay sets"));
    }
    let (set_overlays, bindings) = overlays_from_sets(sets, engine.package().dataset_hash())?;
    overlays.extend(set_overlays);
    Ok(bindings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENARIO: &str = r#"{"base": {"matrix": {"sources": [{"lat": 52.0, "lng": 21.0}], "targets": [{"lat": 52.0, "lng": 21.001}], "profile": "wheeled"}}}"#;

    fn paths(warnings: &[wire::Warning]) -> Vec<(&str, &str)> {
        warnings
            .iter()
            .map(|warning| (warning.code.as_str(), warning.path.as_str()))
            .collect()
    }

    #[test]
    fn hazard_requests_report_unknown_keys_beside_their_overlay_sets() {
        let text = SCENARIO.replacen(
            '{',
            r#"{"apiVersion": 1, "colour": "red", "overlaySets": [{"format": "wayfarer-overlay-set", "formatVersion": 1, "setId": "s", "version": 1, "hue": 2}], "#,
            1,
        );
        let parsed = ScenarioWorkflowRequest::from_wire(&text).unwrap();
        assert_eq!(parsed.request.overlay_sets.len(), 1);
        assert_eq!(
            paths(&parsed.warnings),
            [
                ("unknown_key", "overlaySets[0].hue"),
                ("unknown_key", "colour")
            ]
        );
        // The same request read plainly, without the warnings.
        let plain: ScenarioWorkflowRequest = serde_json::from_str(&text).unwrap();
        assert_eq!(plain, parsed.request);

        let scan = r#"{"origins": [{"lat": 52.0, "lng": 21.0}], "destinations": [{"lat": 52.0, "lng": 21.001}], "profile": "wheeled", "candidates": {"edges": [1], "colour": 3}}"#;
        let parsed = CriticalityWorkflowRequest::from_wire(scan).unwrap();
        assert!(parsed.request.overlay_sets.is_empty());
        assert_eq!(
            paths(&parsed.warnings),
            [("unknown_key", "candidates.colour")]
        );
    }

    #[test]
    fn hazard_requests_check_the_api_version_and_their_shape() {
        let text = SCENARIO.replacen('{', r#"{"apiVersion": 2, "#, 1);
        assert_eq!(
            ScenarioWorkflowRequest::from_wire(&text)
                .unwrap_err()
                .code(),
            "unsupported_api_version"
        );
        assert!(ScenarioWorkflowRequest::from_wire("[]").is_err());
        assert!(ScenarioWorkflowRequest::from_wire(r#"{"base": {}}"#).is_err());
        assert!(CriticalityWorkflowRequest::from_wire("{not json").is_err());
    }
}
