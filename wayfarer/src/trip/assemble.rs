//! Stitching the legs into one result: geometry, maneuvers, costs, recosts,
//! SAR reports and the route's explanation.

use super::{
    MAX_ROUTE_OUTPUT_EDGE_IDS, MAX_ROUTE_OUTPUT_GEOMETRY_POINTS, MAX_ROUTE_OUTPUT_MANEUVERS,
    MAX_ROUTE_OUTPUT_RECOSTS, RouteAlternatives, RouteExplanation, RouteExplanationKind,
    RouteExplanationSeverity, RouteLocationMatch, RouteResult, RouteSegment, RouteSegmentShape,
    RouteSummaryDiagnostics, too_large,
};
use crate::geometry::{GeometryFormat, encode_into};
use crate::phrasebook::{Phrase, Phrasebook};
use crate::sar::RouteSarReport;
use crate::{
    GeoPoint, RouteAlternative, RouteCostDriverKind, RouteCostDriverSummary, RouteCostSummary,
    RouteDiagnostics, RouteEdgeAttribution, RouteFailure, RouteManeuver, RouteManeuverKind,
    RouteOverlayDiagnostics, RoutePolicySummary, RouteRecostSummary, RouteShapeQualityFlag,
};

pub(super) fn assemble_result(
    segments: Vec<RouteSegment>,
    overlay_diagnostics: RouteOverlayDiagnostics,
    alternatives_requested: bool,
    phrasebook: &Phrasebook,
) -> Result<RouteResult, RouteFailure> {
    let mut location_matches = vec![RouteLocationMatch::default(); segments.len() + 1];
    for (index, route) in segments
        .iter()
        .enumerate()
        .filter_map(|(index, segment)| segment.as_routed().map(|route| (index, route)))
    {
        location_matches[index].outgoing = Some(route.origin.clone());
        location_matches[index + 1].incoming = Some(route.destination.clone());
    }
    let mut edge_ids = Vec::new();
    let mut geometry = Vec::<GeoPoint>::new();
    let mut maneuvers = Vec::new();
    let mut edge_attributions = Vec::new();
    let mut shape_segments = Vec::new();
    let mut distance_m = 0.0;
    let mut duration_s = 0.0;
    let mut cost = 0.0;
    let mut visited_edge_count = 0;
    let mut settled_node_count = 0;
    let mut product_diagnostics = RouteSummaryDiagnostics::default();

    for (segment_index, segment) in segments.iter().enumerate() {
        distance_m += segment.distance_m();
        duration_s += segment.duration_s();
        cost += segment.cost();
        // A leg joins the previous one at their shared point; one starting
        // elsewhere keeps its first point, so the gap stays in the geometry.
        let joins_previous = geometry
            .last()
            .zip(segment.geometry().first())
            .is_some_and(|(last, first)| last.distance_to(*first) < 0.01);
        let waypoint_gap = segment_index > 0 && !joins_previous;
        if waypoint_gap {
            product_diagnostics.waypoint_gap_count += 1;
        }
        let shape_offset = geometry.len() - usize::from(joins_previous);
        geometry.extend(
            segment
                .geometry()
                .iter()
                .copied()
                .skip(usize::from(joins_previous)),
        );
        for maneuver in segment.maneuvers() {
            if segment_index > 0 && maneuver.kind == RouteManeuverKind::Start {
                // The Waypoint maneuver ending the previous leg runs on to
                // this leg's next maneuver in place of its Start. (A direct
                // previous leg ends without one.)
                if let Some(waypoint) =
                    maneuvers
                        .last_mut()
                        .filter(|waypoint: &&mut RouteManeuver| {
                            waypoint.kind == RouteManeuverKind::Waypoint
                                && waypoint.leg_index == Some(segment_index - 1)
                        })
                {
                    waypoint.distance_m = maneuver.distance_m;
                    waypoint.duration_s = maneuver.duration_s;
                    waypoint.end_shape_index = maneuver.end_shape_index + shape_offset;
                }
                continue;
            }
            let mut maneuver = maneuver.clone();
            if segment_index + 1 < segments.len() && maneuver.kind == RouteManeuverKind::Destination
            {
                arrive_at_waypoint(phrasebook, &mut maneuver, segment_index + 1);
            }
            maneuver.begin_shape_index += shape_offset;
            maneuver.end_shape_index += shape_offset;
            maneuver.leg_index = Some(segment_index);
            maneuvers.push(maneuver);
        }
        if let Some(route) = segment.as_routed() {
            for edge_id in &route.edge_ids {
                if edge_ids.last() != Some(edge_id) {
                    edge_ids.push(*edge_id);
                }
            }
            visited_edge_count += route.diagnostics.visited_edge_count;
            settled_node_count += route.diagnostics.settled_node_count;
            accumulate_product_diagnostics(&mut product_diagnostics, &route.diagnostics);
            edge_attributions.extend(route.legs.iter().flat_map(|leg| leg.edges.iter().cloned()));
            let local_segments = route
                .legs
                .iter()
                .flat_map(|leg| &leg.shape_segments)
                .collect::<Vec<_>>();
            let local_segment_count = local_segments.len();
            shape_segments.extend(local_segments.into_iter().enumerate().map(
                |(local_index, local)| {
                    let mut segment = local.clone();
                    segment.begin_shape_index += shape_offset;
                    segment.end_shape_index += shape_offset;
                    let touches_waypoint = (segment_index > 0 && local_index == 0)
                        || (segment_index + 1 < segments.len()
                            && local_index + 1 == local_segment_count);
                    if touches_waypoint
                        && !segment
                            .quality_flags
                            .contains(&RouteShapeQualityFlag::WaypointSplit)
                    {
                        segment
                            .quality_flags
                            .push(RouteShapeQualityFlag::WaypointSplit);
                    }
                    if waypoint_gap && local_index == 0 {
                        segment
                            .quality_flags
                            .push(RouteShapeQualityFlag::WaypointGap);
                    }
                    RouteSegmentShape {
                        route_segment_index: segment_index,
                        segment,
                    }
                },
            ));
        }
    }
    let alternative_geometry_count = segments
        .iter()
        .filter_map(RouteSegment::as_routed)
        .flat_map(|route| &route.alternatives)
        .map(|alternative| alternative.geometry.len())
        .sum::<usize>();
    let exposed_geometry_count = geometry.len()
        + segments
            .iter()
            .map(|segment| segment.geometry().len())
            .sum::<usize>()
        + alternative_geometry_count.saturating_mul(2);
    if exposed_geometry_count > MAX_ROUTE_OUTPUT_GEOMETRY_POINTS {
        return Err(too_large("output geometry"));
    }
    let exposed_edge_id_count = edge_ids.len()
        + segments
            .iter()
            .filter_map(RouteSegment::as_routed)
            .map(|route| route.edge_ids.len())
            .sum::<usize>()
        + segments
            .iter()
            .filter_map(RouteSegment::as_routed)
            .flat_map(|route| &route.alternatives)
            .map(|alternative| alternative.edge_ids.len())
            .sum::<usize>()
            .saturating_mul(2);
    let alternative_attribution_count = segments
        .iter()
        .filter_map(RouteSegment::as_routed)
        .flat_map(|route| &route.alternatives)
        .flat_map(|alternative| &alternative.legs)
        .map(|leg| leg.edges.len())
        .fold(0usize, usize::saturating_add);
    let alternative_shape_segment_count = segments
        .iter()
        .filter_map(RouteSegment::as_routed)
        .flat_map(|route| &route.alternatives)
        .flat_map(|alternative| &alternative.legs)
        .map(|leg| leg.shape_segments.len())
        .fold(0usize, usize::saturating_add);
    if exposed_edge_id_count
        .saturating_add(edge_attributions.len())
        .saturating_add(shape_segments.len())
        .saturating_add(alternative_attribution_count)
        .saturating_add(alternative_shape_segment_count)
        > MAX_ROUTE_OUTPUT_EDGE_IDS
    {
        return Err(too_large("output route attribution"));
    }
    let exposed_maneuver_count = maneuvers.len()
        + segments
            .iter()
            .map(|segment| segment.maneuvers().len())
            .sum::<usize>()
        + segments
            .iter()
            .filter_map(RouteSegment::as_routed)
            .flat_map(|route| &route.alternatives)
            .map(|alternative| alternative.maneuvers.len())
            .sum::<usize>()
            .saturating_mul(2);
    if exposed_maneuver_count > MAX_ROUTE_OUTPUT_MANEUVERS {
        return Err(too_large("output maneuvers"));
    }
    let alternatives = if !alternatives_requested {
        RouteAlternatives::NotRequested
    } else if segments.len() > 1 {
        RouteAlternatives::UnavailableForMultiLeg
    } else if let Some(route) = segments[0].as_routed() {
        RouteAlternatives::Computed(route.alternatives.clone())
    } else {
        RouteAlternatives::UnavailableForDirectLeg
    };
    let routed_segment_count = segments
        .iter()
        .filter(|segment| segment.as_routed().is_some())
        .count();
    let policy_summary = segments
        .iter()
        .find_map(RouteSegment::as_routed)
        .map(|route| route.policy_summary.clone());
    let recosts = aggregate_recosts(&segments)?;
    let qualified_access = segments
        .iter()
        .filter_map(RouteSegment::as_routed)
        .flat_map(|route| route.qualified_access.iter().cloned())
        .collect::<Vec<_>>();
    let sar = merge_sar_reports(&segments);
    let cost_summary = summarize_costs(&edge_attributions);
    let explanations = explain_route(
        &edge_attributions,
        policy_summary.as_ref(),
        &cost_summary,
        &overlay_diagnostics,
    );
    product_diagnostics.segment_count = segments.len();
    product_diagnostics.routed_segment_count = routed_segment_count;
    product_diagnostics.direct_segment_count = segments.len() - routed_segment_count;
    product_diagnostics.visited_edge_count = visited_edge_count;
    product_diagnostics.settled_node_count = settled_node_count;
    product_diagnostics.projected_overlay_count = overlay_diagnostics.projected_geometry_count;
    product_diagnostics.warning_edge_count = edge_attributions
        .iter()
        .filter(|edge| edge.has_warning_overlay)
        .count();
    let elevation =
        crate::types::RouteElevation::sum(segments.iter().map(|segment| match segment {
            RouteSegment::Routed(route) => route.elevation,
            _ => None,
        }));
    Ok(RouteResult {
        diagnostics: product_diagnostics,
        segments,
        location_matches,
        edge_ids,
        geometry,
        polyline6: None,
        geojson: None,
        distance_m,
        duration_s,
        cost,
        maneuvers,
        recosts,
        edge_attributions,
        shape_segments,
        alternatives,
        policy_summary,
        cost_summary,
        explanations,
        overlay_diagnostics,
        overlay_uses: Vec::new(),
        overlay_windows: None,
        leg_times: Vec::new(),
        leg_choices: Vec::new(),
        qualified_access,
        sar,
        elevation,
    })
}

/// Moves every geometry of `result` into its `format` encoding, last, once
/// nothing reads the points any more. Shape indexes stay valid: the
/// encodings keep every vertex.
pub(super) fn encode_geometry(result: &mut RouteResult, format: GeometryFormat) {
    if format.is_points() {
        return;
    }
    fn alternative(format: GeometryFormat, alternative: &mut RouteAlternative) {
        encode_into(
            format,
            &mut alternative.geometry,
            &mut alternative.polyline6,
            &mut alternative.geojson,
        );
        for leg in &mut alternative.legs {
            encode_into(
                format,
                &mut leg.geometry,
                &mut leg.polyline6,
                &mut leg.geojson,
            );
        }
    }
    encode_into(
        format,
        &mut result.geometry,
        &mut result.polyline6,
        &mut result.geojson,
    );
    for segment in &mut result.segments {
        match segment {
            RouteSegment::Routed(route) => {
                encode_into(
                    format,
                    &mut route.geometry,
                    &mut route.polyline6,
                    &mut route.geojson,
                );
                for leg in &mut route.legs {
                    encode_into(
                        format,
                        &mut leg.geometry,
                        &mut leg.polyline6,
                        &mut leg.geojson,
                    );
                }
                for each in &mut route.alternatives {
                    alternative(format, each);
                }
            }
            RouteSegment::Direct(leg) => {
                encode_into(
                    format,
                    &mut leg.geometry,
                    &mut leg.polyline6,
                    &mut leg.geojson,
                );
            }
        }
    }
    if let RouteAlternatives::Computed(alternatives) = &mut result.alternatives {
        for each in alternatives {
            alternative(format, each);
        }
    }
}

/// Turns a non-final leg's destination maneuver into the arrival at waypoint
/// `endpoint_index`, its text in `phrasebook`'s language.
fn arrive_at_waypoint(
    phrasebook: &Phrasebook,
    maneuver: &mut RouteManeuver,
    endpoint_index: usize,
) {
    let instruction = phrasebook.say(Phrase::Waypoint, &[("number", &endpoint_index.to_string())]);
    maneuver.kind = RouteManeuverKind::Waypoint;
    maneuver.instruction_key = "route.waypoint".to_string();
    maneuver.concise_instruction = instruction.clone();
    maneuver.instruction = instruction;
    maneuver
        .instruction_parameters
        .insert("waypoint_index".to_string(), endpoint_index.to_string());
}

/// The SAR reports of the routed legs as one: their uses in route order and
/// totals over all of them.
fn merge_sar_reports(segments: &[RouteSegment]) -> Option<RouteSarReport> {
    let reports = segments
        .iter()
        .filter_map(RouteSegment::as_routed)
        .filter_map(|route| route.sar.as_ref())
        .collect::<Vec<_>>();
    let first = reports.first()?;
    let uses = reports
        .iter()
        .flat_map(|report| report.uses.iter().cloned())
        .collect::<Vec<_>>();
    let mut totals = Vec::<crate::RouteSarUseTotal>::new();
    for total in reports.iter().flat_map(|report| &report.totals) {
        match totals.iter_mut().find(|merged| merged.kind == total.kind) {
            Some(merged) => {
                merged.count += total.count;
                merged.length_m += total.length_m;
                merged.added_cost_s += total.added_cost_s;
            }
            None => totals.push(total.clone()),
        }
    }
    totals.sort_by_key(|total| total.kind);
    Some(RouteSarReport {
        enabled: first.enabled.clone(),
        uses,
        totals,
    })
}

fn aggregate_recosts(segments: &[RouteSegment]) -> Result<Vec<RouteRecostSummary>, RouteFailure> {
    let mut recosts = Vec::<RouteRecostSummary>::new();
    for incoming in segments
        .iter()
        .filter_map(RouteSegment::as_routed)
        .flat_map(|route| &route.recosts)
    {
        merge_recost(&mut recosts, incoming)?;
    }
    if recosts.iter().any(|recost| {
        !recost.distance_m.is_finite()
            || recost.distance_m < 0.0
            || recost
                .cost
                .is_some_and(|value| !value.is_finite() || value < 0.0)
            || recost
                .duration_s
                .is_some_and(|value| !value.is_finite() || value < 0.0)
            || !recost.turn_penalty_total.is_finite()
            || recost.turn_penalty_total < 0.0
    }) {
        return Err(too_large("output recost values"));
    }
    Ok(recosts)
}

pub(super) fn merge_recost(
    recosts: &mut Vec<RouteRecostSummary>,
    incoming: &RouteRecostSummary,
) -> Result<(), RouteFailure> {
    let Some(existing) = recosts
        .iter_mut()
        .find(|recost| recost.profile == incoming.profile)
    else {
        recosts.push(*incoming);
        return if recosts.len() > MAX_ROUTE_OUTPUT_RECOSTS {
            Err(too_large("output recosts"))
        } else {
            Ok(())
        };
    };
    existing.accessible &= incoming.accessible;
    existing.distance_m += incoming.distance_m;
    existing.cost = existing
        .cost
        .zip(incoming.cost)
        .map(|(left, right)| left + right);
    existing.duration_s = existing
        .duration_s
        .zip(incoming.duration_s)
        .map(|(left, right)| left + right);
    existing.blocked_edge_count = existing
        .blocked_edge_count
        .saturating_add(incoming.blocked_edge_count);
    existing.inaccessible_edge_count = existing
        .inaccessible_edge_count
        .saturating_add(incoming.inaccessible_edge_count);
    existing.destination_only_penalty_count = existing
        .destination_only_penalty_count
        .saturating_add(incoming.destination_only_penalty_count);
    existing.ford_penalty_count = existing
        .ford_penalty_count
        .saturating_add(incoming.ford_penalty_count);
    existing.toll_penalty_count = existing
        .toll_penalty_count
        .saturating_add(incoming.toll_penalty_count);
    existing.ferry_penalty_count = existing
        .ferry_penalty_count
        .saturating_add(incoming.ferry_penalty_count);
    existing.gate_penalty_count = existing
        .gate_penalty_count
        .saturating_add(incoming.gate_penalty_count);
    existing.access_restriction_penalty_count = existing
        .access_restriction_penalty_count
        .saturating_add(incoming.access_restriction_penalty_count);
    existing.overlay_multiplier_count = existing
        .overlay_multiplier_count
        .saturating_add(incoming.overlay_multiplier_count);
    existing.turn_penalty_total += incoming.turn_penalty_total;
    Ok(())
}

#[allow(deprecated)]
pub(super) fn accumulate_product_diagnostics(
    summary: &mut RouteSummaryDiagnostics,
    diagnostics: &RouteDiagnostics,
) {
    summary.inaccessible_edge_count += diagnostics.inaccessible_edge_count;
    summary.destination_only_penalty_count += diagnostics.destination_only_penalty_count;
    summary.ford_penalty_count += diagnostics.ford_penalty_count;
    summary.toll_penalty_count += diagnostics.toll_penalty_count;
    summary.ferry_penalty_count += diagnostics.ferry_penalty_count;
    summary.gate_penalty_count += diagnostics.gate_penalty_count;
    summary.access_restriction_penalty_count += diagnostics.access_restriction_penalty_count;
    summary.overlay_multiplier_count += diagnostics.overlay_multiplier_count;
    summary.ssvg_partial_edge_fragment_used_count +=
        diagnostics.ssvg_partial_edge_fragment_used_count;
    summary.ssvg_connector_used_count += diagnostics.ssvg_connector_used_count;
    summary.ssvg_endpoint_connector_used_count += diagnostics.ssvg_endpoint_connector_used_count;
    summary.ssvg_road_entry_connector_used_count +=
        diagnostics.ssvg_road_entry_connector_used_count;
    summary.ssvg_road_bypass_connector_used_count +=
        diagnostics.ssvg_road_bypass_connector_used_count;
    summary.ssvg_cross_country_connector_used_count +=
        diagnostics.ssvg_cross_country_connector_used_count;
    summary.origin_candidate_count += diagnostics.origin_candidate_count;
    summary.destination_candidate_count += diagnostics.destination_candidate_count;
    summary.rejected_candidate_count += diagnostics.rejected_candidate_count;
    summary.origin_rejected_candidate_count += diagnostics.origin_rejected_candidate_count;
    summary.destination_rejected_candidate_count +=
        diagnostics.destination_rejected_candidate_count;
    summary.origin_best_candidate_score_basis_points = diagnostics
        .origin_best_candidate_score_basis_points
        .or(summary.origin_best_candidate_score_basis_points);
    summary.destination_best_candidate_score_basis_points = diagnostics
        .destination_best_candidate_score_basis_points
        .or(summary.destination_best_candidate_score_basis_points);
}

fn summarize_costs(edges: &[RouteEdgeAttribution]) -> RouteCostSummary {
    let mut summary = RouteCostSummary {
        attributed_edge_count: edges.len(),
        conditional_restriction_edge_count: edges
            .iter()
            .filter(|edge| !edge.conditional_restrictions.is_empty())
            .count(),
        ..RouteCostSummary::default()
    };
    let mut drivers = [
        (RouteCostDriverKind::ProfileTime, 0.0),
        (RouteCostDriverKind::RoadType, 0.0),
        (RouteCostDriverKind::Surface, 0.0),
        (RouteCostDriverKind::TrackQuality, 0.0),
        (RouteCostDriverKind::RoadUse, 0.0),
        (RouteCostDriverKind::Overlay, 0.0),
        (RouteCostDriverKind::Avoidance, 0.0),
        (RouteCostDriverKind::Turns, 0.0),
    ];

    for edge in edges {
        let cost = edge.cost_breakdown;
        summary.costed_edge_count += 1;
        summary.total_cost += cost.total_cost;
        summary.turn_penalty_total += cost.turn_penalty;
        if cost.profile_time_factor > 1.0 {
            summary.profile_time_penalty_count += 1;
        }
        summary.max_profile_time_factor = summary
            .max_profile_time_factor
            .max(cost.profile_time_factor);
        if (cost.overlay_multiplier - 1.0).abs() > f64::EPSILON {
            summary.overlay_multiplier_count += 1;
        }
        summary.max_overlay_multiplier =
            summary.max_overlay_multiplier.max(cost.overlay_multiplier);
        if cost.avoided_edge_penalty > 1.0 {
            summary.avoided_penalty_count += 1;
        }
        let road_use = cost.toll_penalty
            * cost.ferry_penalty
            * cost.gate_penalty
            * cost.access_restriction_penalty
            * cost.destination_only_penalty;
        if road_use > 1.0 {
            summary.road_use_penalty_count += 1;
        }
        summary.max_road_use_penalty = summary.max_road_use_penalty.max(road_use);

        add_driver(
            &mut drivers,
            RouteCostDriverKind::ProfileTime,
            positive_extra(cost.base_distance_cost, cost.profile_time_factor),
        );
        add_driver(
            &mut drivers,
            RouteCostDriverKind::RoadType,
            positive_extra(
                cost.base_distance_cost * cost.profile_time_factor,
                cost.road_type_factor,
            ),
        );
        add_driver(
            &mut drivers,
            RouteCostDriverKind::Surface,
            positive_extra(cost.base_distance_cost, cost.surface_factor),
        );
        add_driver(
            &mut drivers,
            RouteCostDriverKind::TrackQuality,
            positive_extra(cost.base_distance_cost, cost.tracktype_factor)
                + positive_extra(cost.base_distance_cost, cost.smoothness_factor),
        );
        add_driver(
            &mut drivers,
            RouteCostDriverKind::RoadUse,
            positive_extra(cost.base_distance_cost, road_use),
        );
        add_driver(
            &mut drivers,
            RouteCostDriverKind::Overlay,
            positive_extra(cost.base_distance_cost, cost.overlay_multiplier),
        );
        add_driver(
            &mut drivers,
            RouteCostDriverKind::Avoidance,
            positive_extra(cost.base_distance_cost, cost.avoided_edge_penalty),
        );
        add_driver(&mut drivers, RouteCostDriverKind::Turns, cost.turn_penalty);
    }
    summary.dominant_driver = drivers
        .into_iter()
        .filter(|(_, cost)| *cost > f64::EPSILON)
        .max_by(|(_, left), (_, right)| left.total_cmp(right))
        .map(|(kind, cost)| RouteCostDriverSummary { kind, cost });
    summary
}

fn add_driver(drivers: &mut [(RouteCostDriverKind, f64)], kind: RouteCostDriverKind, cost: f64) {
    if let Some((_, total)) = drivers.iter_mut().find(|(candidate, _)| *candidate == kind) {
        *total += cost;
    }
}

fn positive_extra(base: f64, factor: f64) -> f64 {
    if base.is_finite() && factor.is_finite() && base > 0.0 && factor > 1.0 {
        base * (factor - 1.0)
    } else {
        0.0
    }
}

fn explain_route(
    edges: &[RouteEdgeAttribution],
    policy: Option<&RoutePolicySummary>,
    cost: &RouteCostSummary,
    overlay: &RouteOverlayDiagnostics,
) -> Vec<RouteExplanation> {
    let mut explanations = Vec::new();
    if let Some(driver) = cost.dominant_driver {
        explanations.push(RouteExplanation {
            kind: RouteExplanationKind::DominantCostDriver(driver.kind),
            severity: RouteExplanationSeverity::Cost,
            edge_count: Some(cost.costed_edge_count),
            value: Some(driver.cost),
        });
    }
    if overlay.projected_geometry_count > 0
        || policy.is_some_and(|policy| {
            policy.dynamic_overlay_partial_split_edge_count > 0
                || policy.dynamic_overlay_virtual_connector_count > 0
        })
    {
        explanations.push(RouteExplanation {
            kind: RouteExplanationKind::DynamicOverlay,
            severity: RouteExplanationSeverity::Warning,
            edge_count: Some(
                overlay.area_inside_edge_count
                    + overlay.area_intersecting_edge_count
                    + overlay.area_near_edge_count,
            ),
            value: policy.map(|policy| policy.dynamic_overlay_virtual_connector_count as f64),
        });
    }
    if policy
        .is_some_and(|policy| policy.fixed_speed_kph.is_some() || policy.top_speed_kph.is_some())
    {
        explanations.push(RouteExplanation {
            kind: RouteExplanationKind::SpeedPolicy,
            severity: RouteExplanationSeverity::Info,
            edge_count: None,
            value: policy.and_then(|policy| policy.fixed_speed_kph.or(policy.top_speed_kph)),
        });
    }
    if cost.conditional_restriction_edge_count > 0 {
        explanations.push(RouteExplanation {
            kind: RouteExplanationKind::ConditionalRestrictions,
            severity: RouteExplanationSeverity::Warning,
            edge_count: Some(cost.conditional_restriction_edge_count),
            value: None,
        });
    }
    let constrained = edges
        .iter()
        .filter(|edge| {
            edge.has_gate
                || edge.is_access_restricted
                || edge.is_destination_only
                || edge.is_toll
                || edge.is_ferry
                || edge.has_ford
        })
        .count();
    if constrained > 0 {
        explanations.push(RouteExplanation {
            kind: RouteExplanationKind::AccessConstraints,
            severity: RouteExplanationSeverity::Warning,
            edge_count: Some(constrained),
            value: Some(cost.max_road_use_penalty),
        });
    }
    explanations.truncate(6);
    explanations
}
