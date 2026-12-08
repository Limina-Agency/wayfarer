//! Area isochrones (polygon reachability): an isochrone whose origin is a
//! polygon. Every road with a stretch inside the area seeds the expansion at
//! zero, as a set of origin candidates on those roads, so the point
//! isochrone's search, its destination-only handling and its polygons apply
//! unchanged.

use crate::graph_view::PackageGraphView;
use crate::types::{
    GeoPoint, MobilityProfile, RouteAreaIsochroneRequest, RouteAreaIsochroneResult, RouteError,
    RouteIsochroneDirection, RouteIsochroneRequest,
};
use wayfarer_package::directed_geometry;

use super::OriginCandidates;

/// The most vertices an area may have
/// (`limits::MAX_REQUEST_DYNAMIC_GEOMETRY_POINTS` bounds every geometry a
/// request carries).
const MAX_AREA_VERTICES: usize = crate::limits::MAX_REQUEST_DYNAMIC_GEOMETRY_POINTS;

impl crate::search::RoutingEngine {
    /// Reachability of an area (see [`RouteAreaIsochroneRequest`]): the
    /// isochrone of every road inside the polygon, forward (where can one
    /// get from the area) or reverse (how soon can one reach the area from
    /// anywhere). `NoCandidate` with endpoint `area` when no road the
    /// profile may use has a stretch inside it.
    pub fn area_isochrone(
        &self,
        request: RouteAreaIsochroneRequest,
    ) -> Result<RouteAreaIsochroneResult, RouteError> {
        let mut point = point_request(&request)?;
        validate_area(&request.area)?;
        super::validate_request(&point)?;
        self.ready_for(&point)?;
        self.validate_sar(&point.options, point.profile)?;
        crate::trip::apply_query_overlays(
            self,
            &point.overlays,
            point.traffic_speeds.as_ref(),
            point.profile,
            point.departure_at_ms,
            &mut point.options,
        )?;
        point.options.cancellation.check()?;
        let origins = area_candidates(
            self.route_graph_view(),
            &request.area,
            point.profile,
            point.direction,
        )?;
        let mut result = self.isochrone_of(&point, &origins)?;
        super::polygon::draw(
            self.route_graph_view().routing_package().view(),
            &point,
            &mut result,
        );
        Ok(area_result(&point, origins.candidates.len(), result))
    }
}

/// The point isochrone request an area request runs as: its origin is the
/// area's first vertex, which never snaps (the area's roads are its
/// candidates).
pub(crate) fn point_request(
    request: &RouteAreaIsochroneRequest,
) -> Result<RouteIsochroneRequest, RouteError> {
    let first = *request.area.first().ok_or(RouteError::InvalidRequest {
        reason: "isochrone area",
    })?;
    let mut point = RouteIsochroneRequest::new(first, request.profile, request.contours.clone());
    point.options = request.options.clone();
    point.max_expansion_edge_count = request.max_expansion_edge_count;
    point.overlays = request.overlays.clone();
    point.departure_at_ms = request.departure_at_ms;
    point.traffic_speeds = request.traffic_speeds.clone();
    point.include_edge_ids = request.include_edge_ids;
    point.order = request.order;
    point.polygons = request.polygons.clone();
    point.direction = request.direction;
    Ok(point)
}

/// An area is a ring of 3 to [`MAX_AREA_VERTICES`] valid points (a closing
/// point equal to the first is allowed) that spans some area.
pub(crate) fn validate_area(area: &[GeoPoint]) -> Result<(), RouteError> {
    if area.len() > MAX_AREA_VERTICES {
        return Err(RouteError::RequestTooLarge {
            what: "isochrone area vertices",
        });
    }
    let ring = ring(area);
    let spans = ring.len() >= 3 && signed_area(ring).abs() > 0.0;
    if !spans || area.iter().any(|point| crate::trip::invalid_point(*point)) {
        return Err(RouteError::InvalidRequest {
            reason: "isochrone area",
        });
    }
    Ok(())
}

/// The area's ring without a closing point.
fn ring(area: &[GeoPoint]) -> &[GeoPoint] {
    match area {
        [first, .., last] if area.len() > 3 && first == last => &area[..area.len() - 1],
        _ => area,
    }
}

/// Twice the ring's signed area, in square degrees.
fn signed_area(ring: &[GeoPoint]) -> f64 {
    ring.iter()
        .zip(ring.iter().cycle().skip(1))
        .map(|(a, b)| a.lng * b.lat - b.lng * a.lat)
        .sum()
}

/// Whether `point` lies inside `ring` (even-odd rule, in degrees).
fn inside(point: GeoPoint, ring: &[GeoPoint]) -> bool {
    let mut inside = false;
    let mut previous = ring[ring.len() - 1];
    for current in ring {
        if (current.lat > point.lat) != (previous.lat > point.lat)
            && point.lng
                < (previous.lng - current.lng) * (point.lat - current.lat)
                    / (previous.lat - current.lat)
                    + current.lng
        {
            inside = !inside;
        }
        previous = *current;
    }
    inside
}

/// Where segment `a`–`b` crosses each side of `ring`, as parameters in
/// (0, 1) along it.
fn crossings(a: GeoPoint, b: GeoPoint, ring: &[GeoPoint], out: &mut Vec<f64>) {
    let (dx, dy) = (b.lng - a.lng, b.lat - a.lat);
    for (c, d) in ring.iter().zip(ring.iter().cycle().skip(1)) {
        let (ex, ey) = (d.lng - c.lng, d.lat - c.lat);
        let denominator = dx * ey - dy * ex;
        if denominator == 0.0 {
            continue;
        }
        let (fx, fy) = (c.lng - a.lng, c.lat - a.lat);
        let t = (fx * ey - fy * ex) / denominator;
        let u = (fx * dy - fy * dx) / denominator;
        if t > 0.0 && t < 1.0 && (0.0..=1.0).contains(&u) {
            out.push(t);
        }
    }
}

/// The stretches of a polyline inside `ring`, as `(start, end)` fractions
/// of its length, in order.
pub(crate) fn inside_stretches(geometry: &[GeoPoint], ring: &[GeoPoint]) -> Vec<(f64, f64)> {
    let lengths = geometry
        .windows(2)
        .map(|pair| pair[0].distance_to(pair[1]))
        .collect::<Vec<_>>();
    let total = lengths.iter().sum::<f64>();
    let mut stretches = Vec::<(f64, f64)>::new();
    if geometry.len() < 2 || total <= f64::EPSILON {
        if geometry.first().is_some_and(|point| inside(*point, ring)) {
            stretches.push((0.0, 1.0));
        }
        return stretches;
    }
    let mut before = 0.0;
    let mut cuts = Vec::new();
    for (pair, length) in geometry.windows(2).zip(&lengths) {
        cuts.clear();
        cuts.push(0.0);
        crossings(pair[0], pair[1], ring, &mut cuts);
        cuts.push(1.0);
        cuts.sort_by(f64::total_cmp);
        for piece in cuts.windows(2) {
            let (from, to) = (piece[0], piece[1]);
            if to <= from {
                continue;
            }
            let middle = (from + to) / 2.0;
            let probe = GeoPoint::new(
                pair[0].lat + (pair[1].lat - pair[0].lat) * middle,
                pair[0].lng + (pair[1].lng - pair[0].lng) * middle,
            );
            if !inside(probe, ring) {
                continue;
            }
            let (start, end) = (
                (before + from * length) / total,
                (before + to * length) / total,
            );
            match stretches.last_mut() {
                Some(last) if (last.1 - start).abs() <= 1e-12 => last.1 = end,
                _ => stretches.push((start, end)),
            }
        }
        before += length;
    }
    for stretch in &mut stretches {
        stretch.0 = stretch.0.clamp(0.0, 1.0);
        stretch.1 = stretch.1.clamp(0.0, 1.0);
    }
    stretches
}

/// The area's roads as origin candidates, all of one origin: every edge the
/// profile may use with a stretch inside the area, at the fraction from which
/// it covers that stretch at no cost. Forward, an edge starts where its last
/// stretch inside ends (the rest is travel out of the area); reverse, it
/// covers the edge up to where its first stretch inside starts. Edges come
/// in ascending edge id order.
pub(crate) fn area_candidates(
    view: &PackageGraphView,
    area: &[GeoPoint],
    profile: MobilityProfile,
    direction: RouteIsochroneDirection,
) -> Result<OriginCandidates, RouteError> {
    let ring = ring(area);
    let (mut min, mut max) = (ring[0], ring[0]);
    for point in ring {
        min = GeoPoint::new(min.lat.min(point.lat), min.lng.min(point.lng));
        max = GeoPoint::new(max.lat.max(point.lat), max.lng.max(point.lng));
    }
    let mask = profile.mobility_mode_mask();
    let mut records = view
        .candidate_edges_in_envelope(min.lat, min.lng, max.lat, max.lng)
        .into_iter()
        .filter(|record| record.edge.mobility_mode_mask & mask != 0)
        .collect::<Vec<_>>();
    records.sort_by_key(|record| record.edge.edge_id);
    records.dedup_by_key(|record| record.edge.edge_id);
    let mut candidates = Vec::new();
    for record in &records {
        let geometry = directed_geometry(&record.shared_info, record.edge.traversal_direction);
        let stretches = inside_stretches(&geometry, ring);
        let (Some(first), Some(last)) = (stretches.first(), stretches.last()) else {
            continue;
        };
        let fraction = match direction {
            RouteIsochroneDirection::Forward => last.1,
            RouteIsochroneDirection::Reverse => first.0,
        };
        candidates.push(crate::search::via_location(record, fraction));
    }
    let Some(first) = candidates.first().cloned() else {
        return Err(RouteError::NoCandidate { endpoint: "area" });
    };
    Ok(OriginCandidates {
        targets: vec![0; candidates.len()],
        candidates,
        snapped: vec![first],
    })
}

/// An area isochrone's result from the point isochrone's. A bucket keeps no
/// boundary fragment on an edge it reaches in full: a road inside the area
/// is reached at its end (forward) or start (reverse) at zero, while paths
/// from the area's other roads still cross it.
pub(crate) fn area_result(
    request: &RouteIsochroneRequest,
    area_edge_count: usize,
    result: crate::types::RouteIsochroneResult,
) -> RouteAreaIsochroneResult {
    let mut buckets = result.buckets;
    for bucket in &mut buckets {
        let edge_ids = &bucket.edge_ids;
        bucket
            .boundary_fragments
            .retain(|fragment| edge_ids.binary_search(&fragment.edge_id).is_err());
        if !request.include_edge_ids {
            bucket.edge_ids = Vec::new();
        }
        bucket.edge_origins = Vec::new();
        for fragment in &mut bucket.boundary_fragments {
            fragment.origin = None;
        }
    }
    RouteAreaIsochroneResult {
        area_edge_count,
        buckets,
        visited_edge_count: result.visited_edge_count,
        settled_node_count: result.settled_node_count,
        truncated: result.truncated,
        polygons: result.polygons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Vec<GeoPoint> {
        vec![
            GeoPoint::new(0.0, 0.0),
            GeoPoint::new(0.0, 0.001),
            GeoPoint::new(0.001, 0.001),
            GeoPoint::new(0.001, 0.0),
        ]
    }

    fn near(left: &[(f64, f64)], right: &[(f64, f64)]) -> bool {
        left.len() == right.len()
            && left
                .iter()
                .zip(right)
                .all(|(a, b)| (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3)
    }

    #[test]
    fn stretches_inside_a_square() {
        let ring = square();
        // Straight across the middle: the middle half.
        let across = [
            GeoPoint::new(0.0005, -0.0005),
            GeoPoint::new(0.0005, 0.0015),
        ];
        assert!(near(&inside_stretches(&across, &ring), &[(0.25, 0.75)]));
        // Wholly inside, over several segments.
        let within = [
            GeoPoint::new(0.0002, 0.0002),
            GeoPoint::new(0.0008, 0.0002),
            GeoPoint::new(0.0008, 0.0008),
        ];
        assert!(near(&inside_stretches(&within, &ring), &[(0.0, 1.0)]));
        // Wholly outside.
        let outside = [GeoPoint::new(0.002, 0.0), GeoPoint::new(0.002, 0.001)];
        assert!(inside_stretches(&outside, &ring).is_empty());
        // Starting inside, leaving at a bend's vertex is no gap.
        let leaving = [
            GeoPoint::new(0.0005, 0.0005),
            GeoPoint::new(0.0005, 0.001),
            GeoPoint::new(0.0005, 0.0015),
        ];
        assert!(near(&inside_stretches(&leaving, &ring), &[(0.0, 0.5)]));
    }

    #[test]
    fn stretches_of_a_street_that_leaves_and_enters_again() {
        // A U open to the north: the street along its middle row crosses
        // both arms.
        let ring = [
            GeoPoint::new(0.0, 0.0),
            GeoPoint::new(0.0, 0.003),
            GeoPoint::new(0.003, 0.003),
            GeoPoint::new(0.003, 0.002),
            GeoPoint::new(0.001, 0.002),
            GeoPoint::new(0.001, 0.001),
            GeoPoint::new(0.003, 0.001),
            GeoPoint::new(0.003, 0.0),
        ];
        let street = [GeoPoint::new(0.002, -0.001), GeoPoint::new(0.002, 0.004)];
        assert!(near(
            &inside_stretches(&street, &ring),
            &[(0.2, 0.4), (0.6, 0.8)]
        ));
    }

    #[test]
    fn areas_need_three_points_that_span_some_area() {
        let mut closed = square();
        closed.push(closed[0]);
        assert!(validate_area(&square()).is_ok());
        assert!(validate_area(&closed).is_ok());
        assert!(validate_area(&square()[..2]).is_err());
        // A triangle closed on itself has three points.
        let triangle = [closed[0], closed[1], closed[2], closed[0]];
        assert!(validate_area(&triangle).is_ok());
        assert!(validate_area(&[closed[0], closed[1], closed[0]]).is_err());
    }
}
