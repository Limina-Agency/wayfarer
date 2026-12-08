//! Route requests as a host sends them to a routing source: the engine's
//! [`RouteRequest`] plus the overlay sets ([`crate::overlay_set`]) and the
//! precompiled mobility input that join it, routed against one source and
//! reported with the source's id and revision.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use wayfarer::limits::{
    MAX_ROUTE_PROVENANCE_VALUES, MAX_ROUTE_STRING_BYTES, MAX_ROUTE_TOTAL_STRING_BYTES,
};
use wayfarer::wire;
use wayfarer::{
    RouteDynamicOverlay, RouteEdgeCostMultiplierRange, RouteEdgeRange, RouteExplanation,
    RouteExplanationKind, RouteExplanationSeverity, RouteFailure, RouteOptions, RouteRequest,
    RouteResult, RoutingEngine,
};

use crate::RoutingSourceId;
use crate::include::{RouteResultPart, RouteSegmentSummary};
use crate::overlay_set::{RouteOverlaySet, RouteOverlaySetBinding, overlays_from_sets};

/// The most mobility adjustments (edge ids, ranges, connectors) one request
/// may carry.
pub const MAX_WORKFLOW_MOBILITY_ADJUSTMENTS: usize = 100_000;
/// The most overlay sets one workflow request may carry.
pub const MAX_WORKFLOW_OVERLAY_SETS: usize = 16;

/// The source a workflow is routed against, as its result reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteWorkflowSourceContext {
    pub source_id: RoutingSourceId,
    pub revision: String,
    pub cache_hit: bool,
}

/// Portable, precompiled mobility influence.
///
/// Loading patches and sampling an elevation source are deliberately outside
/// the route kernel. The hybrid-routing compiler turns those artifacts into
/// these edge/range adjustments and an optional dynamic overlay; therefore DEM
/// slope still changes route costs without giving this service package paths,
/// raster formats, or renderer imagery.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteWorkflowMobilityInput {
    #[serde(default)]
    pub blocked_edge_ids: BTreeSet<u64>,
    #[serde(default)]
    pub blocked_edge_ranges: Vec<RouteEdgeRange>,
    #[serde(default)]
    pub warning_edge_ids: BTreeSet<u64>,
    #[serde(default)]
    pub warning_edge_ranges: Vec<RouteEdgeRange>,
    #[serde(default)]
    pub edge_cost_multipliers: BTreeMap<u64, f64>,
    #[serde(default)]
    pub edge_cost_multiplier_ranges: Vec<RouteEdgeCostMultiplierRange>,
    #[serde(default)]
    pub dynamic_overlay: Option<RouteDynamicOverlay>,
    /// Connector overlays keyed by their stable workflow leg index. These are
    /// merged only for the corresponding routed leg, preventing endpoint nodes
    /// from exposing another leg's origin/destination connectors.
    #[serde(default)]
    pub leg_dynamic_overlays: BTreeMap<usize, RouteDynamicOverlay>,
    #[serde(default)]
    pub provenance: RouteWorkflowMobilityProvenance,
}

wayfarer::with_setters!(RouteWorkflowMobilityInput {
    with_blocked_edge_ids(blocked_edge_ids: impl IntoIterator<Item = u64>),
    with_blocked_edge_ranges(blocked_edge_ranges: impl IntoIterator<Item = RouteEdgeRange>),
    with_warning_edge_ids(warning_edge_ids: impl IntoIterator<Item = u64>),
    with_warning_edge_ranges(warning_edge_ranges: impl IntoIterator<Item = RouteEdgeRange>),
    with_edge_cost_multipliers(edge_cost_multipliers: impl IntoIterator<Item = (u64, f64)>),
    with_edge_cost_multiplier_ranges(edge_cost_multiplier_ranges: impl IntoIterator<Item = RouteEdgeCostMultiplierRange>),
    with_dynamic_overlay(dynamic_overlay: Some(RouteDynamicOverlay)),
    with_leg_dynamic_overlays(leg_dynamic_overlays: impl IntoIterator<Item = (usize, RouteDynamicOverlay)>),
    with_provenance(provenance: RouteWorkflowMobilityProvenance),
});

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteWorkflowMobilityProvenance {
    #[serde(default)]
    pub policy_version: Option<String>,
    #[serde(default)]
    pub patch_ids: Vec<String>,
    #[serde(default)]
    pub source_ids: Vec<String>,
    #[serde(default)]
    pub model_versions: Vec<String>,
    /// Identifies the elevation/cost model already folded into range costs.
    #[serde(default)]
    pub elevation_model_version: Option<String>,
    #[serde(default)]
    pub impact_tier_counts: BTreeMap<String, usize>,
    #[serde(default)]
    pub connector_ids: Vec<String>,
    #[serde(default)]
    pub connector_source_chunk_ids: Vec<String>,
    #[serde(default)]
    pub partial_edge_split_count: usize,
    #[serde(default)]
    pub connector_count: usize,
    #[serde(default)]
    pub endpoint_connector_count: usize,
    #[serde(default)]
    pub road_bypass_connector_count: usize,
    #[serde(default)]
    pub cross_country_connector_count: usize,
    #[serde(default)]
    pub cross_country_no_coverage: bool,
    #[serde(default)]
    pub slope_applied: bool,
}

wayfarer::with_setters!(RouteWorkflowMobilityProvenance {
    with_policy_version(policy_version: Some(impl Into<String>)),
    with_patch_ids(patch_ids: impl IntoIterator<Item = String>),
    with_source_ids(source_ids: impl IntoIterator<Item = String>),
    with_model_versions(model_versions: impl IntoIterator<Item = String>),
    with_elevation_model_version(elevation_model_version: Some(impl Into<String>)),
    with_impact_tier_counts(impact_tier_counts: impl IntoIterator<Item = (String, usize)>),
    with_connector_ids(connector_ids: impl IntoIterator<Item = String>),
    with_connector_source_chunk_ids(connector_source_chunk_ids: impl IntoIterator<Item = String>),
    with_partial_edge_split_count(partial_edge_split_count: usize),
    with_connector_count(connector_count: usize),
    with_endpoint_connector_count(endpoint_connector_count: usize),
    with_road_bypass_connector_count(road_bypass_connector_count: usize),
    with_cross_country_connector_count(cross_country_connector_count: usize),
    with_cross_country_no_coverage(cross_country_no_coverage: bool),
    with_slope_applied(slope_applied: bool),
});

/// A route request to a routing source: the engine's request (its fields at
/// the top level of the JSON) plus overlay sets and mobility input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteWorkflowRequest {
    #[serde(flatten)]
    pub route: RouteRequest,
    #[serde(default)]
    pub overlay_provenance: RouteWorkflowOverlayProvenance,
    #[serde(default)]
    pub mobility: Option<RouteWorkflowMobilityInput>,
    /// Overlay sets (`crate::overlay_set`) whose live items join the
    /// request's overlays, bound edges where a set is bound to this package,
    /// re-projected geometry otherwise. Sets with one `setId` are merged
    /// first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_sets: Vec<RouteOverlaySet>,
    /// The optional parts of the result to keep ([`RouteResultPart`]);
    /// absent, all of them. `[]` keeps the core alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<BTreeSet<RouteResultPart>>,
}

wayfarer::with_setters!(RouteWorkflowRequest {
    with_route(route: RouteRequest),
    with_overlay_provenance(overlay_provenance: RouteWorkflowOverlayProvenance),
    with_mobility(mobility: Some(RouteWorkflowMobilityInput)),
    with_overlay_sets(overlay_sets: impl IntoIterator<Item = RouteOverlaySet>),
    with_include(include: Some(BTreeSet<RouteResultPart>)),
});

impl From<RouteRequest> for RouteWorkflowRequest {
    fn from(route: RouteRequest) -> Self {
        Self {
            route,
            overlay_provenance: RouteWorkflowOverlayProvenance::default(),
            mobility: None,
            overlay_sets: Vec::new(),
            include: None,
        }
    }
}

/// The fields a [`RouteWorkflowRequest`] adds beside the route's own, read
/// apart from them so that the wire layer checks both
/// ([`RouteWorkflowRequest::from_wire`]).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowFields {
    #[serde(default)]
    overlay_provenance: RouteWorkflowOverlayProvenance,
    #[serde(default)]
    mobility: Option<RouteWorkflowMobilityInput>,
    #[serde(default)]
    overlay_sets: Vec<RouteOverlaySet>,
    #[serde(default)]
    include: Option<BTreeSet<RouteResultPart>>,
}

/// The JSON keys of [`WorkflowFields`].
const WORKFLOW_KEYS: [&str; 4] = ["overlayProvenance", "mobility", "overlaySets", "include"];

impl RouteWorkflowRequest {
    /// Reads a route request from the wire ([`wayfarer::wire`]): checks its
    /// `apiVersion` and reports unknown keys, alias spellings and deprecated
    /// values at every level, the route's fields included (serde's
    /// `flatten`, which plain deserializing uses, hides them).
    pub fn from_wire(text: &str) -> Result<wire::Parsed<Self>, wire::WireError> {
        let value: serde_json::Value = serde_json::from_str(text)
            .map_err(|error| wire::WireError::Invalid(error.to_string()))?;
        Self::from_wire_value(value)
    }

    /// [`Self::from_wire`] on JSON already parsed.
    pub fn from_wire_value(
        mut value: serde_json::Value,
    ) -> Result<wire::Parsed<Self>, wire::WireError> {
        wire::take_api_version(&mut value)?;
        let reader = wire::Reader::new();
        let serde_json::Value::Object(mut route) = value else {
            // Not an object: the plain error says what was expected.
            let request = reader.read::<Self>(&value, "")?;
            return Ok(wire::Parsed {
                request,
                warnings: reader.into_warnings(),
            });
        };
        let mut fields = serde_json::Map::new();
        for key in WORKFLOW_KEYS {
            if let Some(field) = route.remove(key) {
                fields.insert(key.to_string(), field);
            }
        }
        let fields: WorkflowFields = reader.read(&serde_json::Value::Object(fields), "")?;
        let route: RouteRequest = reader.read(&serde_json::Value::Object(route), "")?;
        Ok(wire::Parsed {
            request: Self {
                route,
                overlay_provenance: fields.overlay_provenance,
                mobility: fields.mobility,
                overlay_sets: fields.overlay_sets,
                include: fields.include,
            },
            warnings: reader.into_warnings(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteWorkflowOverlayProvenance {
    #[serde(default)]
    pub policy_version: Option<String>,
    #[serde(default)]
    pub source_ids: Vec<String>,
}

wayfarer::with_setters!(RouteWorkflowOverlayProvenance {
    with_policy_version(policy_version: Some(impl Into<String>)),
    with_source_ids(source_ids: impl IntoIterator<Item = String>),
});

/// The engine's route (its fields at the top level of the JSON) with the
/// source it ran on and what the service added to the request.
///
/// With an `include` list, the parts it leaves out are empty, and its JSON
/// has no `costBreakdown` in edge attributions unless the list names it
/// (the Rust result keeps them).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename_all = "camelCase"))]
pub struct RouteWorkflowResult {
    pub source_id: RoutingSourceId,
    pub revision: String,
    pub cache_hit: bool,
    #[cfg_attr(feature = "schema", schemars(flatten))]
    pub route: RouteResult,
    pub overlay_provenance: RouteWorkflowOverlayProvenance,
    pub mobility_provenance: Option<RouteWorkflowMobilityProvenance>,
    /// How each overlay set reached the request.
    pub overlay_sets: Vec<RouteOverlaySetBinding>,
    /// Each leg in brief, when `include` leaves out `segments`.
    #[cfg_attr(feature = "schema", schemars(skip_serializing_if = "Option::is_none"))]
    pub segment_summaries: Option<Vec<RouteSegmentSummary>>,
    /// The request's `include` list, when it has one.
    #[cfg_attr(feature = "schema", schemars(skip_serializing_if = "Option::is_none"))]
    pub include: Option<BTreeSet<RouteResultPart>>,
}

impl Serialize for RouteWorkflowResult {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Json<'a, R: Serialize> {
            source_id: &'a RoutingSourceId,
            revision: &'a str,
            cache_hit: bool,
            #[serde(flatten)]
            route: R,
            overlay_provenance: &'a RouteWorkflowOverlayProvenance,
            mobility_provenance: &'a Option<RouteWorkflowMobilityProvenance>,
            overlay_sets: &'a [RouteOverlaySetBinding],
            #[serde(skip_serializing_if = "Option::is_none")]
            segment_summaries: Option<&'a [RouteSegmentSummary]>,
            #[serde(skip_serializing_if = "Option::is_none")]
            include: Option<&'a BTreeSet<RouteResultPart>>,
        }
        fn json<R: Serialize>(this: &RouteWorkflowResult, route: R) -> Json<'_, R> {
            Json {
                source_id: &this.source_id,
                revision: &this.revision,
                cache_hit: this.cache_hit,
                route,
                overlay_provenance: &this.overlay_provenance,
                mobility_provenance: &this.mobility_provenance,
                overlay_sets: &this.overlay_sets,
                segment_summaries: this.segment_summaries.as_deref(),
                include: this.include.as_ref(),
            }
        }
        let omits_cost_breakdowns = self
            .include
            .as_ref()
            .is_some_and(|include| !include.contains(&RouteResultPart::CostBreakdown));
        if omits_cost_breakdowns {
            let mut route = serde_json::to_value(&self.route).map_err(serde::ser::Error::custom)?;
            crate::include::strip_cost_breakdowns(&mut route);
            json(self, route).serialize(serializer)
        } else {
            json(self, &self.route).serialize(serializer)
        }
    }
}

#[derive(Debug, Error)]
pub enum RouteWorkflowError {
    #[error("invalid route workflow request: {0}")]
    InvalidRequest(&'static str),
    #[error("route workflow request exceeds service bounds: {0}")]
    RequestTooLarge(&'static str),
    #[error("overlay set rejected: {0}")]
    OverlaySet(#[from] crate::overlay_set::OverlaySetError),
    /// The engine refused or failed the route (`segment_index` names a failed
    /// leg).
    #[error("{0}")]
    Route(Box<RouteFailure>),
}

impl From<RouteFailure> for RouteWorkflowError {
    fn from(failure: RouteFailure) -> Self {
        Self::Route(Box::new(failure))
    }
}

/// Routes `request` on `engine` (the source's): overlay sets join its
/// overlays and mobility input its options, then the engine routes it.
pub fn compile_route_workflow(
    engine: &RoutingEngine,
    source: RouteWorkflowSourceContext,
    request: RouteWorkflowRequest,
) -> Result<RouteWorkflowResult, RouteWorkflowError> {
    if source.revision.trim().is_empty()
        || source.revision.len() > crate::MAX_SOURCE_REVISION_BYTES
        || source.revision.chars().any(char::is_control)
    {
        return Err(RouteWorkflowError::InvalidRequest("source revision"));
    }
    validate_workflow(&request)?;
    let RouteWorkflowRequest {
        mut route,
        overlay_provenance,
        mobility,
        overlay_sets,
        include,
    } = request;
    // Overlay sets join the request's overlays, merged per set id.
    let (set_overlays, set_bindings) =
        overlays_from_sets(overlay_sets, engine.package().dataset_hash())?;
    route.overlays.extend(set_overlays);
    let mobility_adjustment_count = mobility
        .as_ref()
        .map(mobility_adjustment_count_of)
        .unwrap_or(0);
    let mobility_provenance = mobility.as_ref().map(|input| input.provenance.clone());
    if let Some(mobility) = mobility {
        for (leg_index, overlay) in apply_mobility(mobility, &mut route.options) {
            let target = route.leg_dynamic_overlays.remove(&leg_index);
            let mut merged = target;
            RouteDynamicOverlay::merge_into(&mut merged, overlay);
            route
                .leg_dynamic_overlays
                .insert(leg_index, merged.expect("merged overlay"));
        }
    }
    let mut route = engine.route(route)?;
    route.diagnostics.mobility_adjustment_count = mobility_adjustment_count;
    if mobility_provenance
        .as_ref()
        .is_some_and(|value| !value.patch_ids.is_empty() || !value.source_ids.is_empty())
    {
        // After the cost driver and dynamic-overlay explanations.
        let at = route
            .explanations
            .iter()
            .position(|explanation| {
                !matches!(
                    explanation.kind,
                    RouteExplanationKind::DominantCostDriver(_)
                        | RouteExplanationKind::DynamicOverlay
                )
            })
            .unwrap_or(route.explanations.len());
        route.explanations.insert(
            at,
            RouteExplanation {
                kind: RouteExplanationKind::MobilityPolicy,
                severity: RouteExplanationSeverity::Info,
                edge_count: None,
                value: mobility_provenance
                    .as_ref()
                    .map(|value| value.patch_ids.len() as f64),
            },
        );
        route.explanations.truncate(6);
    }
    // Last: `RouteNavigationInput::from_route` and the explanations above
    // read the full route.
    let segment_summaries = include
        .as_ref()
        .and_then(|include| crate::include::strip(&mut route, include));
    Ok(RouteWorkflowResult {
        source_id: source.source_id,
        revision: source.revision,
        cache_hit: source.cache_hit,
        route,
        overlay_provenance,
        mobility_provenance,
        overlay_sets: set_bindings,
        segment_summaries,
        include,
    })
}

/// The parts the engine does not check: overlay sets, mobility input and
/// provenance.
fn validate_workflow(request: &RouteWorkflowRequest) -> Result<(), RouteWorkflowError> {
    if request.overlay_sets.len() > MAX_WORKFLOW_OVERLAY_SETS {
        return Err(RouteWorkflowError::RequestTooLarge("overlay sets"));
    }
    if let Some(mobility) = &request.mobility {
        if mobility_adjustment_count_of(mobility) > MAX_WORKFLOW_MOBILITY_ADJUSTMENTS {
            return Err(RouteWorkflowError::RequestTooLarge("mobility adjustments"));
        }
        if mobility
            .edge_cost_multipliers
            .values()
            .any(|value| !value.is_finite() || *value <= 0.0)
            || mobility
                .edge_cost_multiplier_ranges
                .iter()
                .any(|range| !valid_multiplier_range(*range))
            || mobility
                .blocked_edge_ranges
                .iter()
                .chain(&mobility.warning_edge_ranges)
                .any(|range| !valid_range(*range))
        {
            return Err(RouteWorkflowError::InvalidRequest(
                "mobility edge adjustment",
            ));
        }
        validate_provenance(&mobility.provenance)?;
        let leg_count = request.route.locations.len().saturating_sub(1);
        for leg_index in mobility.leg_dynamic_overlays.keys() {
            if *leg_index >= leg_count
                || request.route.leg_mode(*leg_index) != wayfarer::RouteLegMode::Routed
            {
                return Err(RouteWorkflowError::InvalidRequest(
                    "mobility leg dynamic overlay",
                ));
            }
        }
    }
    validate_overlay_provenance(&request.overlay_provenance)?;
    Ok(())
}

fn apply_mobility(
    input: RouteWorkflowMobilityInput,
    options: &mut RouteOptions,
) -> BTreeMap<usize, RouteDynamicOverlay> {
    let RouteWorkflowMobilityInput {
        blocked_edge_ids,
        blocked_edge_ranges,
        warning_edge_ids,
        warning_edge_ranges,
        edge_cost_multipliers,
        edge_cost_multiplier_ranges,
        dynamic_overlay,
        leg_dynamic_overlays,
        provenance: _,
    } = input;
    options.blocked_edge_ids.extend(blocked_edge_ids);
    options.blocked_edge_ranges.extend(blocked_edge_ranges);
    options.warning_edge_ids.extend(warning_edge_ids);
    options.warning_edge_ranges.extend(warning_edge_ranges);
    for (edge_id, multiplier) in edge_cost_multipliers {
        if multiplier < 1.0 {
            // A discount: as a whole-edge range, so it multiplies with other
            // discounts on the edge instead of losing to a slow-go factor.
            options
                .edge_cost_multiplier_ranges
                .push(RouteEdgeCostMultiplierRange::new(
                    edge_id, 0.0, 1.0, multiplier,
                ));
            continue;
        }
        options
            .edge_cost_multipliers
            .entry(edge_id)
            .and_modify(|current| *current = current.max(multiplier))
            .or_insert(multiplier);
    }
    options
        .edge_cost_multiplier_ranges
        .extend(edge_cost_multiplier_ranges);
    if let Some(incoming) = dynamic_overlay {
        RouteDynamicOverlay::merge_into(&mut options.dynamic_overlay, incoming);
    }
    leg_dynamic_overlays
}

fn validate_overlay_provenance(
    provenance: &RouteWorkflowOverlayProvenance,
) -> Result<(), RouteWorkflowError> {
    let values = provenance.source_ids.len() + usize::from(provenance.policy_version.is_some());
    if values > MAX_ROUTE_PROVENANCE_VALUES {
        return Err(RouteWorkflowError::RequestTooLarge("overlay provenance"));
    }
    let mut strings = provenance
        .source_ids
        .iter()
        .map(String::as_str)
        .chain(provenance.policy_version.as_deref());
    if strings.clone().map(str::len).sum::<usize>() > MAX_ROUTE_TOTAL_STRING_BYTES {
        return Err(RouteWorkflowError::RequestTooLarge(
            "overlay provenance strings",
        ));
    }
    if strings.any(invalid_bounded_string) {
        return Err(RouteWorkflowError::InvalidRequest("overlay provenance"));
    }
    Ok(())
}

fn invalid_bounded_string(value: &str) -> bool {
    value.is_empty() || value.len() > MAX_ROUTE_STRING_BYTES || value.chars().any(char::is_control)
}

fn valid_range(range: RouteEdgeRange) -> bool {
    range.start_fraction.is_finite()
        && range.end_fraction.is_finite()
        && range.start_fraction >= 0.0
        && range.end_fraction <= 1.0
        && range.end_fraction > range.start_fraction
}

fn valid_multiplier_range(range: RouteEdgeCostMultiplierRange) -> bool {
    valid_range(RouteEdgeRange::new(
        range.edge_id,
        range.start_fraction,
        range.end_fraction,
    )) && range.multiplier.is_finite()
        && range.multiplier > 0.0
}

fn mobility_adjustment_count_of(input: &RouteWorkflowMobilityInput) -> usize {
    input.blocked_edge_ids.len()
        + input.blocked_edge_ranges.len()
        + input.warning_edge_ids.len()
        + input.warning_edge_ranges.len()
        + input.edge_cost_multipliers.len()
        + input.edge_cost_multiplier_ranges.len()
        + input
            .dynamic_overlay
            .as_ref()
            .map(|overlay| overlay.split_edge_ranges.len() + overlay.virtual_edges.len())
            .unwrap_or(0)
        + input
            .leg_dynamic_overlays
            .values()
            .map(|overlay| overlay.split_edge_ranges.len() + overlay.virtual_edges.len())
            .sum::<usize>()
}

fn validate_provenance(
    provenance: &RouteWorkflowMobilityProvenance,
) -> Result<(), RouteWorkflowError> {
    let values = provenance.patch_ids.len()
        + provenance.source_ids.len()
        + provenance.model_versions.len()
        + provenance.impact_tier_counts.len()
        + provenance.connector_ids.len()
        + provenance.connector_source_chunk_ids.len()
        + usize::from(provenance.policy_version.is_some())
        + usize::from(provenance.elevation_model_version.is_some());
    if values > MAX_ROUTE_PROVENANCE_VALUES {
        return Err(RouteWorkflowError::RequestTooLarge("mobility provenance"));
    }
    if provenance
        .partial_edge_split_count
        .saturating_add(provenance.connector_count)
        > MAX_WORKFLOW_MOBILITY_ADJUSTMENTS
        || provenance.connector_ids.len() > provenance.connector_count
        || provenance
            .endpoint_connector_count
            .saturating_add(provenance.road_bypass_connector_count)
            .saturating_add(provenance.cross_country_connector_count)
            > provenance.connector_count
        || (provenance.cross_country_no_coverage && provenance.slope_applied)
    {
        return Err(RouteWorkflowError::InvalidRequest(
            "mobility provenance counts",
        ));
    }
    let mut strings = provenance
        .patch_ids
        .iter()
        .chain(&provenance.source_ids)
        .chain(&provenance.model_versions)
        .chain(provenance.impact_tier_counts.keys())
        .chain(&provenance.connector_ids)
        .chain(&provenance.connector_source_chunk_ids)
        .map(String::as_str)
        .chain(provenance.policy_version.as_deref())
        .chain(provenance.elevation_model_version.as_deref());
    if strings.clone().map(str::len).sum::<usize>() > MAX_ROUTE_TOTAL_STRING_BYTES {
        return Err(RouteWorkflowError::RequestTooLarge(
            "mobility provenance strings",
        ));
    }
    if strings.any(invalid_bounded_string) {
        return Err(RouteWorkflowError::InvalidRequest("mobility provenance"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use wayfarer::{GeoPoint, MobilityProfile, RouteLegMode};

    use super::*;

    fn request(legs: Vec<RouteLegMode>) -> RouteWorkflowRequest {
        let mut route = RouteRequest::new(
            GeoPoint::new(52.0, 21.0),
            GeoPoint::new(52.0, 21.1),
            MobilityProfile::OnFoot,
        );
        route.legs = legs;
        RouteWorkflowRequest {
            mobility: Some(RouteWorkflowMobilityInput::default()),
            ..route.into()
        }
    }

    #[test]
    fn mobility_rejects_non_finite_cost_adjustments() {
        let mut request = request(vec![RouteLegMode::Direct]);
        request
            .mobility
            .as_mut()
            .unwrap()
            .edge_cost_multipliers
            .insert(1, f64::NAN);
        assert!(matches!(
            validate_workflow(&request),
            Err(RouteWorkflowError::InvalidRequest(_))
        ));
    }

    #[test]
    fn mobility_leg_overlay_is_not_applied_to_global_options() {
        let mobility = RouteWorkflowMobilityInput {
            dynamic_overlay: Some(RouteDynamicOverlay::from_blocked_ranges(&[
                RouteEdgeRange::new(7, 0.1, 0.2),
            ])),
            leg_dynamic_overlays: BTreeMap::from([(
                1,
                RouteDynamicOverlay::from_blocked_ranges(&[RouteEdgeRange::new(42, 0.25, 0.75)]),
            )]),
            ..RouteWorkflowMobilityInput::default()
        };
        let mut options = RouteOptions::default();

        let leg_overlays = apply_mobility(mobility, &mut options);

        assert_eq!(
            options.dynamic_overlay.as_ref().unwrap().split_edge_ranges[0].edge_id,
            7
        );
        assert_eq!(leg_overlays[&1].split_edge_ranges[0].edge_id, 42);
    }

    #[test]
    fn mobility_leg_overlay_rejects_direct_leg_assignment() {
        let mut request = request(vec![RouteLegMode::Direct]);
        request
            .mobility
            .as_mut()
            .unwrap()
            .leg_dynamic_overlays
            .insert(0, RouteDynamicOverlay::default());
        assert!(matches!(
            validate_workflow(&request),
            Err(RouteWorkflowError::InvalidRequest(
                "mobility leg dynamic overlay"
            ))
        ));
    }

    #[test]
    fn mobility_provenance_rejects_impossible_cross_country_state() {
        let provenance = RouteWorkflowMobilityProvenance {
            cross_country_no_coverage: true,
            slope_applied: true,
            ..RouteWorkflowMobilityProvenance::default()
        };
        assert!(matches!(
            validate_provenance(&provenance),
            Err(RouteWorkflowError::InvalidRequest(
                "mobility provenance counts"
            ))
        ));
    }
}
