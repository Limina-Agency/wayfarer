//! Request validation: limits on locations, overlays, options, hints and
//! dynamic overlays.

use super::{
    MAX_ROUTE_LOCATION_HINTS, MAX_ROUTE_LOCATIONS, MAX_ROUTE_OVERLAY_POINTS,
    MAX_ROUTE_OVERLAY_SPEED_KPH, MAX_ROUTE_OVERLAYS, MAX_ROUTE_PROJECTION_DISTANCE_M,
    MAX_ROUTE_PROVENANCE_VALUES, MAX_ROUTE_STRING_BYTES, MAX_ROUTE_TOTAL_STRING_BYTES,
    OverlayProjections, RouteLegMode, RouteLocation, RouteOverlay, RouteOverlayPolicy,
    RouteRequest, invalid, too_large, window_evaluation_time,
};
use crate::{
    GeoPoint, MobilityProfile, RouteDynamicOverlay, RouteEdgeCostMultiplierRange, RouteEdgeRange,
    RouteError, RouteFailure, RouteOptions, RouteOverlayGeometryKind, RoutingEngine,
};

/// The largest `RouteOptions::utc_offset_s`, either way: a day.
const MAX_UTC_OFFSET_S: u32 = 86_400;

pub(super) fn validate_request(request: &RouteRequest) -> Result<(), RouteFailure> {
    if request.locations.len() < 2 {
        return Err(invalid("at least two locations"));
    }
    if request.locations.len() > MAX_ROUTE_LOCATIONS {
        return Err(too_large("locations"));
    }
    if !request.legs.is_empty() && request.legs.len() != request.locations.len() - 1 {
        return Err(invalid("leg count must equal location count minus one"));
    }
    if !request.leg_departures_at_ms.is_empty() {
        if request.leg_departures_at_ms.len() != request.locations.len() - 1 {
            return Err(invalid(
                "leg departure count must equal location count minus one",
            ));
        }
        if request
            .options
            .costing
            .conditional_restriction_eval_at_ms
            .is_some()
        {
            return Err(invalid(
                "legDeparturesAtMs and conditionalRestrictionEvalAtMs; give one",
            ));
        }
        if request.departure_at_ms.is_none() && request.leg_departures_at_ms[0].is_none() {
            return Err(invalid("leg departures need departureAtMs"));
        }
    }
    if request.locations.iter().any(|location| {
        !location.point.lat.is_finite()
            || !location.point.lng.is_finite()
            || !(-90.0..=90.0).contains(&location.point.lat)
            || !(-180.0..=180.0).contains(&location.point.lng)
    }) {
        return Err(invalid("location coordinates"));
    }
    validate_endpoint_hints(&request.locations)?;
    validate_options(&request.options)?;
    if request.overlays.len() > MAX_ROUTE_OVERLAYS {
        return Err(too_large("overlays"));
    }
    let overlay_point_count = request
        .overlays
        .iter()
        .map(|overlay| overlay.points.len())
        .sum::<usize>();
    if overlay_point_count > MAX_ROUTE_OVERLAY_POINTS {
        return Err(too_large("overlay geometry"));
    }
    for overlay in &request.overlays {
        validate_overlay(overlay)?;
    }
    let leg_count = request.locations.len() - 1;
    for (leg_index, overlay) in &request.leg_dynamic_overlays {
        if *leg_index >= leg_count || request.leg_mode(*leg_index) != RouteLegMode::Routed {
            return Err(invalid("leg dynamic overlay"));
        }
        validate_dynamic_overlay(overlay)?;
    }
    validate_dynamic_overlay_totals(
        request.options.dynamic_overlay.as_ref(),
        request.leg_dynamic_overlays.values(),
    )?;
    Ok(())
}

/// One overlay: its geometry (or explicit edges), its multiplier and speed
/// for its policy, and its time window.
fn validate_overlay(overlay: &RouteOverlay) -> Result<(), RouteFailure> {
    let minimum_points = match overlay.geometry_kind {
        _ if !overlay.edges.is_empty() => 0,
        RouteOverlayGeometryKind::Point => 1,
        RouteOverlayGeometryKind::Line => 2,
        RouteOverlayGeometryKind::Polygon => 3,
    };
    if overlay.points.len() < minimum_points
        || (overlay.edges.is_empty()
            && (overlay.projection_distance_m == 0
                || overlay.projection_distance_m > MAX_ROUTE_PROJECTION_DISTANCE_M))
        || overlay.points.iter().copied().any(invalid_point)
        || overlay.edges.iter().any(|range| !valid_range(*range))
    {
        return Err(invalid("overlay geometry"));
    }
    let multiplier = overlay.cost_multiplier;
    let speed_ok = overlay.speed_kph.is_none_or(|speed| {
        speed.is_finite() && speed > 0.0 && speed <= MAX_ROUTE_OVERLAY_SPEED_KPH
    });
    let valid = match overlay.policy {
        RouteOverlayPolicy::SlowGo => {
            multiplier.is_none_or(|value| value.is_finite() && value > 1.0)
                && overlay.speed_kph.is_none()
        }
        RouteOverlayPolicy::Discount => {
            multiplier.is_none_or(|value| value.is_finite() && value > 0.0 && value < 1.0)
                && speed_ok
                && (multiplier.is_some() || overlay.speed_kph.is_some())
        }
        RouteOverlayPolicy::Open => multiplier.is_none() && speed_ok,
        RouteOverlayPolicy::NoGo | RouteOverlayPolicy::Warning => true,
    };
    if !valid {
        return Err(invalid("overlay cost multiplier"));
    }
    if let (Some(from), Some(to)) = (overlay.valid_from_ms, overlay.valid_to_ms)
        && to <= from
    {
        return Err(invalid("overlay time window"));
    }
    if let Some(source) = &overlay.source
        && (invalid_bounded_string(&source.set_id)
            || invalid_bounded_string(&source.item_id)
            || source.author.as_deref().is_some_and(invalid_bounded_string))
    {
        return Err(invalid("overlay source"));
    }
    Ok(())
}

/// [`validate_options`] for the matrix and isochrone entry points, which
/// fail with a bare [`RouteError`].
pub(crate) fn validate_query_options(options: &RouteOptions) -> Result<(), RouteError> {
    validate_options(options).map_err(|failure| failure.error)
}

/// The overlay checks a route runs ([`MAX_ROUTE_OVERLAYS`],
/// [`MAX_ROUTE_OVERLAY_POINTS`], each overlay's geometry, policy values,
/// window and source), for the matrix, isochrone and nearest entry points.
pub(crate) fn validate_query_overlays(overlays: &[RouteOverlay]) -> Result<(), RouteError> {
    if overlays.len() > MAX_ROUTE_OVERLAYS {
        return Err(RouteError::RequestTooLarge { what: "overlays" });
    }
    if overlays
        .iter()
        .map(|overlay| overlay.points.len())
        .sum::<usize>()
        > MAX_ROUTE_OVERLAY_POINTS
    {
        return Err(RouteError::RequestTooLarge {
            what: "overlay geometry",
        });
    }
    for overlay in overlays {
        validate_overlay(overlay).map_err(|failure| failure.error)?;
    }
    Ok(())
}

/// Resolves a matrix, isochrone or nearest request's evaluation time and
/// folds its overlays into its options as a route does: windows and
/// conditional tags evaluated at one time (`conditional_restriction_eval_at_ms`,
/// else `departure_at_ms`; a windowed overlay without either is refused),
/// overlays for other profiles left out. The options are checked again,
/// since overlays add edge constraints. Then its traffic speeds at the same
/// time (see `traffic::apply_traffic_speeds`).
pub(crate) fn apply_query_overlays(
    engine: &RoutingEngine,
    overlays: &[RouteOverlay],
    traffic: Option<&crate::TrafficSpeedsRef>,
    profile: MobilityProfile,
    departure_at_ms: Option<i64>,
    options: &mut RouteOptions,
) -> Result<(), RouteError> {
    let evaluation_at_ms = crate::time::resolve_evaluation_time(engine, departure_at_ms, options);
    if !overlays.is_empty() {
        let evaluated_at_ms = window_evaluation_time(overlays, evaluation_at_ms)?;
        OverlayProjections::new(engine, overlays, profile).apply(evaluated_at_ms, options);
        validate_query_options(options)?;
    }
    crate::traffic::apply_traffic_speeds(engine, traffic, profile, options)
}

pub(super) fn validate_options(options: &RouteOptions) -> Result<(), RouteFailure> {
    if options.candidate_limit > crate::limits::MAX_REQUEST_CANDIDATES {
        return Err(too_large("candidate limit"));
    }
    if let Some(off_network) = &options.off_network {
        off_network.validate().map_err(|error| match error {
            RouteError::InvalidRequest { reason } => invalid(reason),
            _ => invalid("off_network"),
        })?;
    }
    if options.max_correlation_distance_m > crate::limits::MAX_CORRELATION_DISTANCE_M {
        return Err(too_large("correlation distance"));
    }
    if options.alternatives.requested_alternative_count > 3 {
        return Err(too_large("alternatives"));
    }
    if options
        .utc_offset_s
        .is_some_and(|offset_s| offset_s.unsigned_abs() > MAX_UTC_OFFSET_S)
    {
        return Err(invalid("utcOffsetS is more than a day"));
    }
    let costing_values = [
        options.costing.avoid_tracks,
        options.costing.avoid_paths,
        options.costing.avoid_motorways,
        options.costing.avoid_destination_only,
        options.costing.avoid_tolls,
        options.costing.avoid_ferries,
        options.costing.avoid_gates,
        options.costing.avoid_access_restricted,
        options.costing.prefer_paved,
        options.costing.prefer_known_route_refs,
        options.costing.emergency_override_strength,
        options.alternatives.max_shared_edge_ratio,
        options.alternatives.max_cost_ratio,
    ];
    if costing_values.iter().any(|value| !value.is_finite())
        || options
            .costing
            .fixed_speed_kph
            .is_some_and(|value| !value.is_finite())
        || options
            .costing
            .top_speed_kph
            .is_some_and(|value| !value.is_finite())
    {
        return Err(invalid("costing options"));
    }
    let dynamic_split_range_count = options
        .dynamic_overlay
        .as_ref()
        .map(|overlay| {
            overlay
                .split_edge_ranges
                .iter()
                .map(|split| split.blocked_ranges.len() + split.usable_ranges.len())
                .sum::<usize>()
        })
        .unwrap_or(0);
    if options
        .edge_speed_overrides
        .values()
        .chain(
            options
                .edge_speed_override_ranges
                .iter()
                .map(|range| &range.speed_kph),
        )
        .any(|speed| !speed.is_finite() || *speed <= 0.0 || *speed > MAX_ROUTE_OVERLAY_SPEED_KPH)
        || options.edge_speed_override_ranges.iter().any(|range| {
            !valid_range(RouteEdgeRange {
                edge_id: range.edge_id,
                start_fraction: range.start_fraction,
                end_fraction: range.end_fraction,
            })
        })
    {
        return Err(invalid("speed override"));
    }
    let adjustment_count = options.blocked_edge_ids.len()
        + options.edge_speed_overrides.len()
        + options.edge_speed_override_ranges.len()
        + options.opened_edge_ids.len()
        + options.blocked_edge_ranges.len()
        + options.avoided_edge_ids.len()
        + options.avoided_edge_ranges.len()
        + options.warning_edge_ids.len()
        + options.warning_edge_ranges.len()
        + options.edge_cost_multipliers.len()
        + options.edge_cost_multiplier_ranges.len()
        + dynamic_split_range_count;
    if adjustment_count > crate::limits::MAX_REQUEST_EDGE_CONSTRAINTS {
        return Err(too_large("edge constraints"));
    }
    if options
        .edge_cost_multipliers
        .values()
        .any(|value| !value.is_finite() || *value <= 0.0)
        || options
            .edge_cost_multiplier_ranges
            .iter()
            .any(|range| !valid_multiplier_range(*range))
        || options
            .blocked_edge_ranges
            .iter()
            .chain(&options.warning_edge_ranges)
            .any(|range| !valid_range(*range))
        || options.avoided_edge_ranges.iter().any(|range| {
            !range.start_fraction.is_finite()
                || !range.end_fraction.is_finite()
                || range.start_fraction < 0.0
                || range.end_fraction > 1.0
                || range.end_fraction <= range.start_fraction
        })
    {
        return Err(invalid("edge adjustment"));
    }
    if let Some(overlay) = &options.dynamic_overlay {
        if overlay.split_edge_ranges.len() > crate::limits::MAX_REQUEST_EDGE_CONSTRAINTS {
            return Err(too_large("dynamic split ranges"));
        }
        if overlay.virtual_edges.len() > crate::limits::MAX_REQUEST_DYNAMIC_CONNECTORS {
            return Err(too_large("dynamic connectors"));
        }
        if overlay
            .virtual_edges
            .iter()
            .map(|edge| edge.geometry.len())
            .sum::<usize>()
            > crate::limits::MAX_REQUEST_DYNAMIC_GEOMETRY_POINTS
        {
            return Err(too_large("dynamic connector geometry"));
        }
        validate_dynamic_overlay(overlay)?;
    }
    Ok(())
}

fn validate_endpoint_hints(endpoints: &[RouteLocation]) -> Result<(), RouteFailure> {
    let hint_count = endpoints
        .iter()
        .map(|endpoint| {
            endpoint.options.preferred_road_classes.len()
                + endpoint.options.avoided_road_classes.len()
                + endpoint.options.preferred_route_refs.len()
                + usize::from(endpoint.options.preferred_level.is_some())
        })
        .sum::<usize>();
    if hint_count > MAX_ROUTE_LOCATION_HINTS {
        return Err(too_large("endpoint hints"));
    }
    let mut strings = endpoints.iter().flat_map(|endpoint| {
        endpoint
            .options
            .preferred_route_refs
            .iter()
            .map(String::as_str)
            .chain(endpoint.options.preferred_level.as_deref())
    });
    if strings.clone().map(str::len).sum::<usize>() > MAX_ROUTE_TOTAL_STRING_BYTES {
        return Err(too_large("endpoint hint strings"));
    }
    if strings.any(invalid_bounded_string) {
        return Err(invalid("endpoint hints"));
    }
    Ok(())
}

fn validate_dynamic_overlay(overlay: &RouteDynamicOverlay) -> Result<(), RouteFailure> {
    let nested_range_count = overlay
        .split_edge_ranges
        .iter()
        .map(|split| split.blocked_ranges.len() + split.usable_ranges.len())
        .sum::<usize>();
    if nested_range_count > crate::limits::MAX_REQUEST_EDGE_CONSTRAINTS {
        return Err(too_large("dynamic overlay split ranges"));
    }
    let source_chunk_count = overlay
        .virtual_edges
        .iter()
        .map(|edge| edge.source_chunk_ids.len())
        .sum::<usize>();
    let string_bytes = overlay
        .virtual_edges
        .iter()
        .map(|edge| {
            edge.connector_id.len()
                + edge.provenance.len()
                + edge.source_chunk_ids.iter().map(String::len).sum::<usize>()
        })
        .sum::<usize>();
    if source_chunk_count > MAX_ROUTE_PROVENANCE_VALUES
        || string_bytes > MAX_ROUTE_TOTAL_STRING_BYTES
    {
        return Err(too_large("dynamic overlay provenance"));
    }
    if overlay
        .split_edge_ranges
        .iter()
        .flat_map(|split| split.blocked_ranges.iter().chain(&split.usable_ranges))
        .any(|range| !valid_range(*range))
    {
        return Err(invalid("dynamic overlay split range"));
    }
    for edge in &overlay.virtual_edges {
        if invalid_bounded_string(&edge.connector_id)
            || (!edge.provenance.is_empty() && invalid_bounded_string(&edge.provenance))
            || edge
                .source_chunk_ids
                .iter()
                .any(|value| invalid_bounded_string(value))
            || !edge.distance_m.is_finite()
            || edge.distance_m < 0.0
            || !edge.cost.is_finite()
            || edge.cost < 0.0
            || edge
                .source_fraction
                .into_iter()
                .chain(edge.target_fraction)
                .any(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
            || edge
                .source_point
                .into_iter()
                .chain(edge.target_point)
                .chain(edge.geometry.iter().copied())
                .any(invalid_point)
        {
            return Err(invalid("dynamic overlay connector"));
        }
    }
    Ok(())
}

pub(super) fn validate_dynamic_overlay_totals<'a>(
    request_base: Option<&'a RouteDynamicOverlay>,
    leg_overlays: impl Iterator<Item = &'a RouteDynamicOverlay>,
) -> Result<(), RouteFailure> {
    let overlays = request_base.into_iter().chain(leg_overlays);
    let (connectors, geometry_points, nested_ranges, source_chunks, string_bytes) = overlays.fold(
        (0usize, 0usize, 0usize, 0usize, 0usize),
        |totals, overlay| {
            let overlay_geometry = overlay
                .virtual_edges
                .iter()
                .map(|edge| edge.geometry.len())
                .fold(0usize, usize::saturating_add);
            let overlay_nested_ranges = overlay
                .split_edge_ranges
                .iter()
                .map(|split| split.blocked_ranges.len() + split.usable_ranges.len())
                .fold(0usize, usize::saturating_add);
            let overlay_source_chunks = overlay
                .virtual_edges
                .iter()
                .map(|edge| edge.source_chunk_ids.len())
                .fold(0usize, usize::saturating_add);
            let overlay_string_bytes = overlay
                .virtual_edges
                .iter()
                .map(|edge| {
                    edge.connector_id
                        .len()
                        .saturating_add(edge.provenance.len())
                        .saturating_add(
                            edge.source_chunk_ids
                                .iter()
                                .map(String::len)
                                .fold(0usize, usize::saturating_add),
                        )
                })
                .fold(0usize, usize::saturating_add);
            (
                totals.0.saturating_add(overlay.virtual_edges.len()),
                totals.1.saturating_add(overlay_geometry),
                totals.2.saturating_add(overlay_nested_ranges),
                totals.3.saturating_add(overlay_source_chunks),
                totals.4.saturating_add(overlay_string_bytes),
            )
        },
    );
    if connectors > crate::limits::MAX_REQUEST_DYNAMIC_CONNECTORS {
        return Err(too_large("dynamic connectors"));
    }
    if geometry_points > crate::limits::MAX_REQUEST_DYNAMIC_GEOMETRY_POINTS {
        return Err(too_large("dynamic connector geometry"));
    }
    if nested_ranges > crate::limits::MAX_REQUEST_EDGE_CONSTRAINTS {
        return Err(too_large("dynamic split ranges"));
    }
    if source_chunks > MAX_ROUTE_PROVENANCE_VALUES || string_bytes > MAX_ROUTE_TOTAL_STRING_BYTES {
        return Err(too_large("dynamic overlay provenance"));
    }
    Ok(())
}

pub(crate) fn invalid_point(point: GeoPoint) -> bool {
    !point.lat.is_finite()
        || !point.lng.is_finite()
        || !(-90.0..=90.0).contains(&point.lat)
        || !(-180.0..=180.0).contains(&point.lng)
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
    valid_range(RouteEdgeRange {
        edge_id: range.edge_id,
        start_fraction: range.start_fraction,
        end_fraction: range.end_fraction,
    }) && range.multiplier.is_finite()
        && range.multiplier > 0.0
}
