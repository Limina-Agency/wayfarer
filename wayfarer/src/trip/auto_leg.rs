//! Automatic legs (FEAT-X1b): the engine chooses between the road network
//! and a straight line.
//!
//! The choice is the one a search would make if it had one more arc, from
//! the leg's start straight to its end, priced like every other stretch over
//! open ground (`crate::access`): `cost_factor · d / pace`. So an automatic
//! leg compares costs, not times, and the cost factor says how much slower a
//! road may be before the open ground is worth it.
//!
//! The engine makes the choice, so it also checks what an operator who asks
//! for a [`RouteLegMode::Direct`] leg answers for: the line is at most two
//! access radii long and crosses no motorway and no closed overlay. It still
//! crosses water, rail and buildings, as access stretches do. See
//! `docs/design/off-road.md` section 9.

use serde::{Deserialize, Serialize};

use super::{RouteLegMode, RouteOverlay, RouteOverlayPolicy, RouteSegment};
use crate::access::{ACCESS_BARRIER_END_TOLERANCE_M, AccessPolicy, request_access};
use crate::direct_leg::{DirectRouteLeg, direct_route_leg_at, interpolate_geodesic};
use crate::overlay::line_meets_geometry;
use crate::phrasebook::Phrasebook;
use crate::{
    GeoPoint, LegResult, MobilityProfile, RouteError, RouteFailure, RouteOptions,
    RouteOverlayGeometryKind, RoutingEngine,
};

/// What one automatic leg ([`RouteLegMode::Auto`]) chose, and what it chose
/// between.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteLegChoice {
    /// The leg, as an index into `segments`.
    pub leg_index: usize,
    /// How the leg is travelled: `routed` or `direct`, never `auto`.
    pub mode: RouteLegMode,
    pub reason: RouteLegChoiceReason,
    /// The straight line. Its cost is its time times the off-network cost
    /// factor (and the largest `slow_go` multiplier of the areas it
    /// crosses), which is what the choice compares; a direct leg's own cost
    /// in the result stays its duration.
    pub direct: RouteLegTotals,
    /// The way over the road network, with its off-network stretches. Absent
    /// when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routed: Option<RouteLegTotals>,
}

/// Why an automatic leg is travelled the way it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteLegChoiceReason {
    /// The chosen way costs less (the road network when both cost the same).
    Cheaper,
    /// The road network has no route, so the leg is direct.
    NoRoute,
    /// The straight line costs less but is longer than twice the off-network
    /// radius (`offNetwork.maxRadiusM`), so the leg is routed.
    DirectTooLong,
    /// The straight line costs less but crosses a motorway or a trunk
    /// motorroad at ground level, so the leg is routed.
    DirectCrossesBarrier,
    /// The straight line costs less but crosses an active `no_go` overlay, so
    /// the leg is routed.
    DirectCrossesNoGo,
    /// The straight line costs less at a flat pace, but the request prices
    /// open ground with a pricer, which prices no whole leg, so the leg is
    /// routed.
    DirectNotPriced,
}

/// One way to travel an automatic leg.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteLegTotals {
    pub distance_m: f64,
    pub duration_s: f64,
    /// The cost the choice compares.
    pub cost: f64,
}

/// What every automatic leg of one request is chosen with.
pub(super) struct AutoLegs<'a> {
    engine: &'a RoutingEngine,
    policy: AccessPolicy,
    has_pricer: bool,
}

impl<'a> AutoLegs<'a> {
    /// The choice for a request with automatic legs. It turns the request's
    /// costed access legs on when they are off, so that both ways count all
    /// of the ground between the leg's ends.
    pub(super) fn new(
        engine: &'a RoutingEngine,
        profile: MobilityProfile,
        options: &mut RouteOptions,
    ) -> Self {
        let access = request_access(options).unwrap_or_else(|| {
            options
                .sar
                .as_ref()
                .and_then(crate::sar::RouteSarOptions::off_network_max_leg_m)
                .map(crate::access::sar_access)
                .unwrap_or_default()
        });
        let policy = access.resolve(profile);
        let has_pricer = access.pricer.is_some();
        options.off_network = Some(access);
        Self {
            engine,
            policy,
            has_pricer,
        }
    }

    /// The straight line of an automatic leg, at the request's off-network
    /// pace.
    pub(super) fn direct(
        &self,
        origin: GeoPoint,
        destination: GeoPoint,
        phrasebook: &Phrasebook,
    ) -> DirectRouteLeg {
        direct_route_leg_at(origin, destination, self.policy.pace_mps, phrasebook)
    }

    /// Chooses leg `leg_index` between `direct` and what the search for it
    /// gave, under the `overlays` active on it. `None` in place of the
    /// segment is the straight line. The search's error stands when the
    /// straight line is not allowed either, or when the search did not
    /// finish.
    pub(super) fn choose(
        &self,
        leg_index: usize,
        direct: &DirectRouteLeg,
        routed: Result<LegResult, RouteFailure>,
        overlays: &[&RouteOverlay],
    ) -> Result<(Option<RouteSegment>, RouteLegChoice), RouteFailure> {
        let direct_totals = RouteLegTotals {
            distance_m: direct.distance_m,
            duration_s: direct.duration_s,
            cost: self.policy.cost_factor * direct.duration_s * slow_go(direct, overlays),
        };
        let choice = |mode, reason, routed| RouteLegChoice {
            leg_index,
            mode,
            reason,
            direct: direct_totals,
            routed,
        };
        match routed {
            Ok(route) => {
                let totals = RouteLegTotals {
                    distance_m: route.distance_m,
                    duration_s: route.duration_s,
                    cost: route.cost,
                };
                let kept = if totals.cost <= direct_totals.cost {
                    Some(RouteLegChoiceReason::Cheaper)
                } else {
                    self.refusal(direct, overlays)
                };
                Ok(match kept {
                    Some(reason) => (
                        Some(RouteSegment::Routed(Box::new(route))),
                        choice(RouteLegMode::Routed, reason, Some(totals)),
                    ),
                    None => (
                        None,
                        choice(
                            RouteLegMode::Direct,
                            RouteLegChoiceReason::Cheaper,
                            Some(totals),
                        ),
                    ),
                })
            }
            Err(failure)
                if has_no_route(&failure.error) && self.refusal(direct, overlays).is_none() =>
            {
                Ok((
                    None,
                    choice(RouteLegMode::Direct, RouteLegChoiceReason::NoRoute, None),
                ))
            }
            Err(failure) => Err(failure),
        }
    }

    /// Why the engine may not choose `direct`.
    fn refusal(
        &self,
        direct: &DirectRouteLeg,
        overlays: &[&RouteOverlay],
    ) -> Option<RouteLegChoiceReason> {
        if self.has_pricer {
            Some(RouteLegChoiceReason::DirectNotPriced)
        } else if direct.distance_m > 2.0 * self.policy.radius_m {
            Some(RouteLegChoiceReason::DirectTooLong)
        } else if overlays_met(direct, overlays, RouteOverlayPolicy::NoGo)
            .next()
            .is_some()
        {
            Some(RouteLegChoiceReason::DirectCrossesNoGo)
        } else if self.crosses_barrier(&direct.geometry) {
            Some(RouteLegChoiceReason::DirectCrossesBarrier)
        } else {
            None
        }
    }

    /// Whether `line` crosses an access barrier (a motorway or a trunk
    /// motorroad at ground level) farther than
    /// [`ACCESS_BARRIER_END_TOLERANCE_M`] from its ends, as an access stretch
    /// may not.
    fn crosses_barrier(&self, line: &[GeoPoint]) -> bool {
        let Some(line) = without_ends(line, ACCESS_BARRIER_END_TOLERANCE_M) else {
            return false;
        };
        let request = self.engine.route_graph_view().request();
        let file = self.engine.package().file();
        let graph = file.view();
        let mut classes = wayfarer_package::request::AccessBarrierClasses::default();
        let mut shape = Vec::new();
        line.windows(2).any(|piece| {
            let (a, b) = (piece[0], piece[1]);
            request
                .edges_in_envelope(
                    a.lat.min(b.lat),
                    a.lng.min(b.lng),
                    a.lat.max(b.lat),
                    a.lng.max(b.lng),
                )
                .into_iter()
                .any(|edge| {
                    request.is_access_barrier(edge, &mut classes) && {
                        graph.edge_shape(edge, &mut shape);
                        line_meets_geometry(piece, RouteOverlayGeometryKind::Line, &shape, 0)
                    }
                })
        })
    }
}

/// The largest multiplier of the `slow_go` areas `direct` crosses, for all of
/// it.
fn slow_go(direct: &DirectRouteLeg, overlays: &[&RouteOverlay]) -> f64 {
    overlays_met(direct, overlays, RouteOverlayPolicy::SlowGo)
        .filter(|overlay| overlay.geometry_kind == RouteOverlayGeometryKind::Polygon)
        .map(RouteOverlay::slow_go_multiplier)
        .fold(1.0, f64::max)
}

/// The `overlays` of a policy that `direct` meets.
fn overlays_met<'a>(
    direct: &'a DirectRouteLeg,
    overlays: &'a [&'a RouteOverlay],
    policy: RouteOverlayPolicy,
) -> impl Iterator<Item = &'a RouteOverlay> {
    overlays.iter().copied().filter(move |overlay| {
        overlay.policy == policy
            && line_meets_geometry(
                &direct.geometry,
                overlay.geometry_kind,
                &overlay.points,
                overlay.projection_distance_m,
            )
    })
}

/// `line` without its first and last `margin_m`; `None` when nothing is left.
fn without_ends(line: &[GeoPoint], margin_m: f64) -> Option<Vec<GeoPoint>> {
    let (&first, &last) = line.first().zip(line.last())?;
    let length_m = first.distance_to(last);
    if length_m <= 2.0 * margin_m {
        return None;
    }
    let mut line = line.to_vec();
    let end = line.len() - 1;
    line[0] = interpolate_geodesic(first, last, margin_m / length_m);
    line[end] = interpolate_geodesic(first, last, 1.0 - margin_m / length_m);
    Some(line)
}

/// Whether a search ended with no way over the network, rather than being
/// stopped, invalid or unanswerable.
fn has_no_route(error: &RouteError) -> bool {
    matches!(
        error,
        RouteError::NoCandidate { .. }
            | RouteError::Disconnected
            | RouteError::BlockedCorridor { .. }
            | RouteError::NoPath { .. }
    )
}
