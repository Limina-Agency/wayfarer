//! OSRM v1 result objects (route, leg, step, maneuver, intersection,
//! annotation, waypoint) built from Wayfarer's results and structured
//! guidance.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value, json};
use wayfarer::{
    CorrelatedLocation, GeoPoint, RouteAlternative, RouteEdgeAttribution, RouteLaneIndication,
    RouteManeuver, RouteManeuverKind, RouteSegment, RouteShapeSegment,
};

use super::geometry::{
    SIMPLIFY_TOLERANCE_M, bearing_after, bearing_before, join, lng_lat, round_to, simplify,
};
use super::query::{Annotations, Output, Overview};

/// What OSRM calls the route's weight: Wayfarer's route cost.
pub const WEIGHT_NAME: &str = "cost";

/// One leg of a route as the mapping reads it: its points, its guidance
/// (shape indexes into `geometry`) and the edges under it.
#[derive(Debug, Clone)]
pub struct LegView<'a> {
    pub geometry: &'a [GeoPoint],
    pub maneuvers: &'a [RouteManeuver],
    pub edges: Vec<&'a RouteEdgeAttribution>,
    pub shapes: Vec<&'a RouteShapeSegment>,
    pub distance_m: f64,
    pub duration_s: f64,
    pub cost: f64,
}

impl<'a> LegView<'a> {
    /// One leg of a Wayfarer route (one per pair of consecutive locations).
    pub fn from_segment(segment: &'a RouteSegment) -> Self {
        match segment {
            RouteSegment::Routed(leg) => Self {
                geometry: &leg.geometry,
                maneuvers: &leg.maneuvers,
                edges: leg.legs.iter().flat_map(|part| &part.edges).collect(),
                shapes: shapes_of(leg.legs.iter().map(|part| part.shape_segments.as_slice())),
                distance_m: leg.distance_m,
                duration_s: leg.duration_s,
                cost: leg.cost,
            },
            RouteSegment::Direct(leg) => Self {
                geometry: &leg.geometry,
                maneuvers: std::slice::from_ref(&leg.maneuver),
                edges: Vec::new(),
                shapes: Vec::new(),
                distance_m: leg.distance_m,
                duration_s: leg.duration_s,
                cost: leg.duration_s,
            },
        }
    }

    /// An alternative of a one-leg route.
    pub fn from_alternative(alternative: &'a RouteAlternative) -> Self {
        Self {
            geometry: &alternative.geometry,
            maneuvers: &alternative.maneuvers,
            edges: alternative
                .legs
                .iter()
                .flat_map(|part| &part.edges)
                .collect(),
            shapes: shapes_of(
                alternative
                    .legs
                    .iter()
                    .map(|part| part.shape_segments.as_slice()),
            ),
            distance_m: alternative.distance_m,
            duration_s: alternative.duration_s,
            cost: alternative.cost,
        }
    }
}

/// Shape segments of a leg's parts; with several parts their indexes are
/// not into one geometry, so they are left out (annotations then spread the
/// leg's time by distance).
fn shapes_of<'a>(
    mut parts: impl ExactSizeIterator<Item = &'a [RouteShapeSegment]>,
) -> Vec<&'a RouteShapeSegment> {
    if parts.len() == 1 {
        parts.next().into_iter().flatten().collect()
    } else {
        Vec::new()
    }
}

/// A route object: `distance`, `duration`, `weight`, `weight_name`,
/// `geometry` (unless `overview=false`) and `legs`.
pub fn route_object(legs: &[LegView], output: &Output, mode: &str) -> Map<String, Value> {
    let mut route = Map::new();
    route.insert(
        "distance".into(),
        json!(round_to(legs.iter().map(|leg| leg.distance_m).sum(), 1)),
    );
    route.insert(
        "duration".into(),
        json!(round_to(legs.iter().map(|leg| leg.duration_s).sum(), 1)),
    );
    route.insert(
        "weight".into(),
        json!(round_to(legs.iter().map(|leg| leg.cost).sum(), 1)),
    );
    route.insert("weight_name".into(), json!(WEIGHT_NAME));
    if output.overview != Overview::False {
        let points = join(legs.iter().map(|leg| leg.geometry));
        let points = match output.overview {
            Overview::Simplified => simplify(&points, SIMPLIFY_TOLERANCE_M),
            _ => points,
        };
        route.insert("geometry".into(), output.geometries.encode(&points));
    }
    route.insert(
        "legs".into(),
        Value::Array(
            legs.iter()
                .map(|leg| Value::Object(leg_object(leg, output, mode)))
                .collect(),
        ),
    );
    route
}

/// A route leg: `distance`, `duration`, `weight`, `summary`, `steps` and,
/// when asked, `annotation`.
pub fn leg_object(leg: &LegView, output: &Output, mode: &str) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert("distance".into(), json!(round_to(leg.distance_m, 1)));
    object.insert("duration".into(), json!(round_to(leg.duration_s, 1)));
    object.insert("weight".into(), json!(round_to(leg.cost, 1)));
    object.insert("summary".into(), json!(summary(leg.maneuvers)));
    let steps = if output.steps {
        steps(leg, output, mode)
    } else {
        Vec::new()
    };
    object.insert("steps".into(), Value::Array(steps));
    if output.annotations.any() {
        object.insert("annotation".into(), annotation(leg, output.annotations));
    }
    object
}

/// The names of the (up to) two roads the leg follows longest, in route
/// order, as OSRM's leg `summary`.
pub fn summary(maneuvers: &[RouteManeuver]) -> String {
    let mut by_name: BTreeMap<&str, (f64, usize)> = BTreeMap::new();
    for (order, maneuver) in maneuvers.iter().enumerate() {
        if let Some(name) = maneuver
            .road_name
            .as_deref()
            .filter(|name| !name.is_empty())
        {
            let entry = by_name.entry(name).or_insert((0.0, order));
            entry.0 += maneuver.distance_m;
        }
    }
    let mut names: Vec<(&str, f64, usize)> = by_name
        .into_iter()
        .map(|(name, (distance, order))| (name, distance, order))
        .collect();
    names.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.2.cmp(&b.2)));
    names.truncate(2);
    names.sort_by_key(|(_, _, order)| *order);
    names
        .iter()
        .map(|(name, _, _)| *name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// OSRM's maneuver `type` and `modifier` for a Wayfarer maneuver.
pub fn maneuver_type(maneuver: &RouteManeuver) -> (&'static str, Option<&'static str>) {
    let modifier = modifier(maneuver);
    match maneuver.kind {
        RouteManeuverKind::Start => ("depart", None),
        RouteManeuverKind::Destination | RouteManeuverKind::Waypoint => ("arrive", None),
        _ if maneuver.instruction_key == "route.ramp" => {
            if maneuver.instruction_parameters.contains_key("exit_number") {
                ("off ramp", Some(modifier))
            } else {
                ("on ramp", Some(modifier))
            }
        }
        _ if maneuver.instruction_key == "route.ferry" => ("notification", Some(modifier)),
        RouteManeuverKind::Continue => ("new name", Some(modifier)),
        RouteManeuverKind::Turn => ("turn", Some(modifier)),
        RouteManeuverKind::UTurn => ("turn", Some("uturn")),
        RouteManeuverKind::Keep | RouteManeuverKind::Fork => ("fork", Some(modifier)),
        RouteManeuverKind::Merge => ("merge", Some(modifier)),
        RouteManeuverKind::Roundabout => ("roundabout", Some(modifier)),
        RouteManeuverKind::Hazard => ("notification", Some(modifier)),
    }
}

/// The OSRM modifier: the guidance's own `modifier` parameter, else one
/// from the turn angle with the guidance's thresholds (positive is right).
fn modifier(maneuver: &RouteManeuver) -> &'static str {
    if let Some(modifier) = maneuver.instruction_parameters.get("modifier") {
        return match modifier.as_str() {
            "slight_left" => "slight left",
            "left" => "left",
            "sharp_left" => "sharp left",
            "slight_right" => "slight right",
            "right" => "right",
            "sharp_right" => "sharp right",
            "uturn" => "uturn",
            _ => "straight",
        };
    }
    let Some(angle) = maneuver.turn_angle_deg else {
        return "straight";
    };
    let magnitude = angle.unsigned_abs();
    let right = angle > 0;
    match magnitude {
        0..30 => "straight",
        30..60 if right => "slight right",
        30..60 => "slight left",
        60..120 if right => "right",
        60..120 => "left",
        120..=135 if right => "sharp right",
        120..=135 => "sharp left",
        _ => "uturn",
    }
}

fn lane_indication(indication: RouteLaneIndication) -> &'static str {
    match indication {
        RouteLaneIndication::Through => "straight",
        RouteLaneIndication::SlightLeft => "slight left",
        RouteLaneIndication::Left => "left",
        RouteLaneIndication::SharpLeft => "sharp left",
        RouteLaneIndication::SlightRight => "slight right",
        RouteLaneIndication::Right => "right",
        RouteLaneIndication::SharpRight => "sharp right",
        RouteLaneIndication::Reverse => "uturn",
        // OSRM has no merge marks.
        RouteLaneIndication::None
        | RouteLaneIndication::MergeToLeft
        | RouteLaneIndication::MergeToRight => "none",
    }
}

/// The leg's steps, one per maneuver: the maneuver, then the stretch to the
/// next one.
pub fn steps(leg: &LegView, output: &Output, mode: &str) -> Vec<Value> {
    let geometry = leg.geometry;
    if geometry.is_empty() {
        return Vec::new();
    }
    let last = geometry.len() - 1;
    leg.maneuvers
        .iter()
        .map(|maneuver| {
            let (kind, modifier) = maneuver_type(maneuver);
            let begin = maneuver.begin_shape_index.min(last);
            let end = maneuver.end_shape_index.clamp(begin, last);
            let location = geometry[begin];
            let step_points = if kind == "arrive" || begin == end {
                vec![location, location]
            } else {
                geometry[begin..=end].to_vec()
            };
            let before = (kind != "depart")
                .then(|| bearing_before(geometry, begin))
                .flatten();
            let after = (kind != "arrive")
                .then(|| bearing_after(geometry, begin).or(maneuver.bearing_deg))
                .flatten();

            let mut step_maneuver = Map::new();
            step_maneuver.insert("type".into(), json!(kind));
            if let Some(modifier) = modifier {
                step_maneuver.insert("modifier".into(), json!(modifier));
            }
            step_maneuver.insert("location".into(), lng_lat(location));
            step_maneuver.insert("bearing_before".into(), json!(before.unwrap_or(0)));
            step_maneuver.insert("bearing_after".into(), json!(after.unwrap_or(0)));
            if maneuver.kind == RouteManeuverKind::Roundabout
                && let Some(exit) = maneuver.roundabout_exit_number
            {
                step_maneuver.insert("exit".into(), json!(exit));
            }

            let ferry = maneuver.instruction_key == "route.ferry"
                || maneuver
                    .instruction_parameters
                    .get("ferry")
                    .is_some_and(|value| value == "true");
            let mut step = Map::new();
            step.insert("distance".into(), json!(round_to(maneuver.distance_m, 1)));
            step.insert("duration".into(), json!(round_to(maneuver.duration_s, 1)));
            step.insert("weight".into(), json!(round_to(maneuver.duration_s, 1)));
            // A roundabout step is named after the road it leaves onto, as
            // OSRM's.
            let name = maneuver
                .instruction_parameters
                .get("exit_road_name")
                .filter(|_| maneuver.kind == RouteManeuverKind::Roundabout)
                .or(maneuver.road_name.as_ref());
            step.insert("name".into(), json!(name.cloned().unwrap_or_default()));
            if !maneuver.road_refs.is_empty() {
                step.insert("ref".into(), json!(maneuver.road_refs.join("; ")));
            }
            let toward = maneuver
                .sign_text
                .clone()
                .or_else(|| maneuver.instruction_parameters.get("toward").cloned());
            if let Some(toward) = toward {
                step.insert("destinations".into(), json!(toward));
            }
            if let Some(exit) = maneuver.instruction_parameters.get("exit_number") {
                step.insert("exits".into(), json!(exit));
            }
            step.insert("mode".into(), json!(if ferry { "ferry" } else { mode }));
            step.insert("geometry".into(), output.geometries.encode(&step_points));
            step.insert("maneuver".into(), Value::Object(step_maneuver));
            step.insert(
                "intersections".into(),
                json!([intersection(location, before, after, maneuver)]),
            );
            Value::Object(step)
        })
        .collect()
}

/// The maneuver's intersection: the road in (its bearing back from the
/// junction) and the road out, bearings sorted clockwise as OSRM lists them.
fn intersection(
    location: GeoPoint,
    before: Option<u16>,
    after: Option<u16>,
    maneuver: &RouteManeuver,
) -> Value {
    let mut roads: Vec<(u16, bool, &str)> = Vec::new();
    if let Some(before) = before {
        roads.push(((before + 180) % 360, false, "in"));
    }
    if let Some(after) = after {
        roads.push((after, true, "out"));
    }
    roads.sort_by_key(|(bearing, _, _)| *bearing);
    let mut object = Map::new();
    object.insert("location".into(), lng_lat(location));
    object.insert(
        "bearings".into(),
        json!(roads.iter().map(|road| road.0).collect::<Vec<_>>()),
    );
    object.insert(
        "entry".into(),
        json!(roads.iter().map(|road| road.1).collect::<Vec<_>>()),
    );
    for (index, (_, _, role)) in roads.iter().enumerate() {
        object.insert((*role).into(), json!(index));
    }
    if !maneuver.lanes.is_empty() {
        object.insert(
            "lanes".into(),
            Value::Array(
                maneuver
                    .lanes
                    .iter()
                    .map(|lane| {
                        json!({
                            "indications": lane
                                .indications
                                .iter()
                                .map(|indication| lane_indication(*indication))
                                .collect::<Vec<_>>(),
                            "valid": lane.valid,
                        })
                    })
                    .collect(),
            ),
        );
    }
    Value::Object(object)
}

/// Per pair of consecutive points of the leg: its distance, and the leg's
/// duration spread over the pairs by each edge's speed (the edge under the
/// pair, from the shape segments), scaled so the durations add up to the
/// leg's (junction delays and turn costs included).
pub fn annotation(leg: &LegView, annotations: Annotations) -> Value {
    let geometry = leg.geometry;
    let pairs = geometry.len().saturating_sub(1);
    let distances: Vec<f64> = geometry
        .windows(2)
        .map(|pair| pair[0].distance_to(pair[1]))
        .collect();
    let edges: HashMap<u64, &RouteEdgeAttribution> =
        leg.edges.iter().map(|edge| (edge.edge_id, *edge)).collect();
    let leg_pace = if leg.distance_m > 0.0 {
        leg.duration_s / leg.distance_m
    } else {
        0.0
    };
    let mut paces = vec![leg_pace; pairs];
    for shape in &leg.shapes {
        let Some(edge) = edges.get(&shape.edge_id) else {
            continue;
        };
        if edge.distance_m <= 0.0 {
            continue;
        }
        let pace = edge.duration_s / edge.distance_m;
        for pace_slot in paces
            .iter_mut()
            .take(shape.end_shape_index.min(pairs))
            .skip(shape.begin_shape_index)
        {
            *pace_slot = pace;
        }
    }
    let raw: Vec<f64> = distances
        .iter()
        .zip(&paces)
        .map(|(distance, pace)| distance * pace)
        .collect();
    let total: f64 = raw.iter().sum();
    let scale = if total > 0.0 {
        leg.duration_s / total
    } else {
        0.0
    };
    let durations: Vec<f64> = raw.iter().map(|duration| duration * scale).collect();

    let mut object = Map::new();
    if annotations.distance {
        object.insert(
            "distance".into(),
            json!(
                distances
                    .iter()
                    .map(|value| round_to(*value, 1))
                    .collect::<Vec<_>>()
            ),
        );
    }
    if annotations.duration {
        object.insert(
            "duration".into(),
            json!(
                durations
                    .iter()
                    .map(|value| round_to(*value, 1))
                    .collect::<Vec<_>>()
            ),
        );
    }
    if annotations.weight {
        object.insert(
            "weight".into(),
            json!(
                durations
                    .iter()
                    .map(|value| round_to(*value, 1))
                    .collect::<Vec<_>>()
            ),
        );
    }
    if annotations.speed {
        object.insert(
            "speed".into(),
            json!(
                distances
                    .iter()
                    .zip(&durations)
                    .map(|(distance, duration)| if *duration > 0.0 {
                        round_to(distance / duration, 1)
                    } else {
                        0.0
                    })
                    .collect::<Vec<_>>()
            ),
        );
    }
    Value::Object(object)
}

/// A waypoint object: `hint` (always empty: Wayfarer has no segment hints),
/// `distance` from the input coordinate, `name` and `location`.
pub fn waypoint(location: GeoPoint, distance_m: f64, name: &str) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert("hint".into(), json!(""));
    object.insert("distance".into(), json!(round_to(distance_m, 1)));
    object.insert("name".into(), json!(name));
    object.insert("location".into(), lng_lat(location));
    object
}

/// The waypoint of a correlated location, named from its road (the name or
/// ref the correlator groups candidates by).
pub fn waypoint_of(location: &CorrelatedLocation) -> Map<String, Value> {
    waypoint(
        location.snapped_point,
        location.distance_m,
        &road_name(location),
    )
}

/// The road a correlated location lies on: its name, or its ref.
pub fn road_name(location: &CorrelatedLocation) -> String {
    let key = location.road_group_key.as_deref().unwrap_or_default();
    key.strip_prefix("name:")
        .or_else(|| key.strip_prefix("ref:"))
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osrm::geometry::Geometries;

    fn maneuver(kind: RouteManeuverKind, key: &str, begin: usize, end: usize) -> RouteManeuver {
        RouteManeuver {
            kind,
            instruction_key: key.into(),
            begin_shape_index: begin,
            end_shape_index: end,
            ..Default::default()
        }
    }

    /// East 0.001° (about 80 m at 43.7°N), then north 0.001°.
    fn line() -> Vec<GeoPoint> {
        vec![
            GeoPoint::new(43.7, 7.4),
            GeoPoint::new(43.7, 7.401),
            GeoPoint::new(43.701, 7.401),
        ]
    }

    #[test]
    fn maneuvers_map_to_osrm_types_and_modifiers() {
        let mut turn = maneuver(RouteManeuverKind::Turn, "route.turn", 1, 2);
        turn.instruction_parameters
            .insert("modifier".into(), "slight_left".into());
        assert_eq!(maneuver_type(&turn), ("turn", Some("slight left")));
        turn.instruction_parameters.clear();
        turn.turn_angle_deg = Some(95);
        assert_eq!(maneuver_type(&turn), ("turn", Some("right")));
        turn.turn_angle_deg = Some(-130);
        assert_eq!(maneuver_type(&turn), ("turn", Some("sharp left")));
        turn.turn_angle_deg = Some(170);
        assert_eq!(maneuver_type(&turn), ("turn", Some("uturn")));
        let cases = [
            (RouteManeuverKind::Start, "route.start", "depart"),
            (
                RouteManeuverKind::Destination,
                "route.destination",
                "arrive",
            ),
            (RouteManeuverKind::Waypoint, "route.waypoint", "arrive"),
            (RouteManeuverKind::Continue, "route.continue", "new name"),
            (RouteManeuverKind::UTurn, "route.u_turn", "turn"),
            (RouteManeuverKind::Keep, "route.keep", "fork"),
            (RouteManeuverKind::Fork, "route.fork", "fork"),
            (RouteManeuverKind::Merge, "route.merge", "merge"),
            (
                RouteManeuverKind::Roundabout,
                "route.roundabout",
                "roundabout",
            ),
            (RouteManeuverKind::Hazard, "route.hazard", "notification"),
            (RouteManeuverKind::Turn, "route.ramp", "on ramp"),
            (RouteManeuverKind::Continue, "route.ferry", "notification"),
        ];
        for (kind, key, expected) in cases {
            assert_eq!(
                maneuver_type(&maneuver(kind, key, 0, 1)).0,
                expected,
                "{key}"
            );
        }
        let mut exit = maneuver(RouteManeuverKind::Turn, "route.ramp", 0, 1);
        exit.instruction_parameters
            .insert("exit_number".into(), "12".into());
        assert_eq!(maneuver_type(&exit).0, "off ramp");
        assert_eq!(
            maneuver_type(&maneuver(RouteManeuverKind::UTurn, "route.u_turn", 0, 1)).1,
            Some("uturn")
        );
    }

    #[test]
    fn steps_carry_maneuvers_bearings_and_intersections() {
        let geometry = line();
        let mut start = maneuver(RouteManeuverKind::Start, "route.start", 0, 1);
        start.road_name = Some("Rue A".into());
        start.distance_m = 80.4;
        let mut turn = maneuver(RouteManeuverKind::Turn, "route.turn", 1, 2);
        turn.road_name = Some("Rue B".into());
        turn.road_refs = vec!["D6".into(), "E1".into()];
        turn.turn_angle_deg = Some(-90);
        turn.distance_m = 111.2;
        let mut roundabout = maneuver(RouteManeuverKind::Roundabout, "route.roundabout", 2, 2);
        roundabout.roundabout_exit_number = Some(2);
        roundabout.road_name = Some("Place Ronde".into());
        roundabout
            .instruction_parameters
            .insert("exit_road_name".into(), "Rue C".into());
        let arrive = maneuver(RouteManeuverKind::Destination, "route.destination", 2, 2);
        let maneuvers = [start, turn, arrive];
        let leg = LegView {
            geometry: &geometry,
            maneuvers: &maneuvers,
            edges: Vec::new(),
            shapes: Vec::new(),
            distance_m: 191.6,
            duration_s: 20.0,
            cost: 25.0,
        };
        let output = Output {
            steps: true,
            geometries: Geometries::GeoJson,
            ..Output::default()
        };
        let steps = steps(&leg, &output, "driving");
        assert_eq!(steps.len(), 3);
        let depart = &steps[0];
        assert_eq!(depart["maneuver"]["type"], "depart");
        assert!(depart["maneuver"].get("modifier").is_none());
        assert_eq!(depart["maneuver"]["bearing_before"], 0);
        assert_eq!(depart["maneuver"]["bearing_after"], 90);
        assert_eq!(depart["name"], "Rue A");
        assert_eq!(depart["distance"], 80.4);
        assert_eq!(depart["mode"], "driving");
        assert_eq!(
            depart["geometry"]["coordinates"].as_array().unwrap().len(),
            2
        );
        assert_eq!(depart["intersections"][0]["bearings"], json!([90]));
        assert_eq!(depart["intersections"][0]["out"], 0);
        assert!(depart["intersections"][0].get("in").is_none());

        let turn = &steps[1];
        assert_eq!(turn["maneuver"]["type"], "turn");
        assert_eq!(turn["maneuver"]["modifier"], "left");
        assert_eq!(turn["maneuver"]["bearing_before"], 90);
        assert_eq!(turn["maneuver"]["bearing_after"], 0);
        assert_eq!(turn["maneuver"]["location"], json!([7.401, 43.7]));
        assert_eq!(turn["ref"], "D6; E1");
        // In from the west (bearing 270 back along the road), out north.
        assert_eq!(turn["intersections"][0]["bearings"], json!([0, 270]));
        assert_eq!(turn["intersections"][0]["entry"], json!([true, false]));
        assert_eq!(turn["intersections"][0]["in"], 1);
        assert_eq!(turn["intersections"][0]["out"], 0);

        let arrive = &steps[2];
        assert_eq!(arrive["maneuver"]["type"], "arrive");
        assert_eq!(arrive["maneuver"]["bearing_after"], 0);
        assert_eq!(arrive["maneuver"]["bearing_before"], 0);
        assert_eq!(
            arrive["geometry"]["coordinates"].as_array().unwrap().len(),
            2
        );

        let roundabout_leg = LegView {
            maneuvers: std::slice::from_ref(&roundabout),
            ..leg.clone()
        };
        let steps = super::steps(&roundabout_leg, &output, "driving");
        assert_eq!(steps[0]["maneuver"]["exit"], 2);
        assert_eq!(steps[0]["name"], "Rue C");
    }

    #[test]
    fn routes_and_annotations_add_up() {
        let geometry = line();
        let maneuvers = [
            RouteManeuver {
                road_name: Some("Long road".into()),
                distance_m: 300.0,
                ..maneuver(RouteManeuverKind::Start, "route.start", 0, 1)
            },
            RouteManeuver {
                road_name: Some("Short".into()),
                distance_m: 10.0,
                ..maneuver(RouteManeuverKind::Turn, "route.turn", 1, 1)
            },
            RouteManeuver {
                road_name: Some("Middle".into()),
                distance_m: 100.0,
                ..maneuver(RouteManeuverKind::Turn, "route.turn", 1, 2)
            },
            maneuver(RouteManeuverKind::Destination, "route.destination", 2, 2),
        ];
        assert_eq!(summary(&maneuvers), "Long road, Middle");
        let leg = LegView {
            geometry: &geometry,
            maneuvers: &maneuvers,
            edges: Vec::new(),
            shapes: Vec::new(),
            distance_m: 191.6,
            duration_s: 20.0,
            cost: 25.0,
        };
        let output = Output {
            overview: Overview::Full,
            annotations: Annotations {
                distance: true,
                duration: true,
                speed: true,
                weight: false,
            },
            ..Output::default()
        };
        let route = route_object(&[leg.clone(), leg], &output, "driving");
        assert_eq!(route["distance"], 383.2);
        assert_eq!(route["duration"], 40.0);
        assert_eq!(route["weight"], 50.0);
        assert_eq!(route["weight_name"], "cost");
        assert!(route["geometry"].is_string());
        let legs = route["legs"].as_array().unwrap();
        assert_eq!(legs.len(), 2);
        assert_eq!(legs[0]["steps"], json!([]));
        let annotation = &legs[0]["annotation"];
        assert_eq!(annotation["distance"].as_array().unwrap().len(), 2);
        let durations: f64 = annotation["duration"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_f64().unwrap())
            .sum();
        assert!((durations - 20.0).abs() < 0.2, "{durations}");
        assert!(annotation.get("weight").is_none());
        assert!(annotation["speed"][0].as_f64().unwrap() > 0.0);

        let no_overview = Output {
            overview: Overview::False,
            ..Output::default()
        };
        assert!(
            route_object(&[], &no_overview, "driving")
                .get("geometry")
                .is_none()
        );
    }

    #[test]
    fn waypoints_are_lng_lat_with_an_empty_hint() {
        let point = waypoint(GeoPoint::new(43.7, 7.4), 3.04159, "Quai");
        assert_eq!(
            Value::Object(point),
            json!({"hint": "", "distance": 3.0, "name": "Quai", "location": [7.4, 43.7]})
        );
    }
}
