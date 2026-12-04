//! Speeds and cost factors: vehicle speed selection, per-surface and
//! per-road-type factors.

use wayfarer_package::{RoadEdge, RoadType, SharedEdgeInfo};

use crate::{
    EdgeCostClasses, EdgeCostInputs, LEGGED_MAX_SPEED_KPH, ONFOOT_MAX_SPEED_KPH,
    RouteCostingOptions, RouteSpeedPreference, RouteSpeedSource, SmoothnessCostClass,
    SurfaceCostClass, TracktypeCostClass, WalkwayCostClass, active_conditional_maxspeed_kph,
    normalized_speed_kph,
};

pub fn vehicle_base_speed_kph(edge: &EdgeCostInputs<'_>, options: &RouteCostingOptions) -> f64 {
    if let Some(speed) = normalized_speed_kph(options.fixed_speed_kph) {
        return speed.max(1.0);
    }
    if let Some(speed) = active_conditional_maxspeed_kph(edge.conditional_restrictions, options) {
        return normalized_speed_kph(options.top_speed_kph)
            .map(|top_speed| speed.min(top_speed))
            .unwrap_or(speed)
            .max(1.0);
    }
    let selected = selected_vehicle_speed_kph(edge, options.speed_preference)
        .unwrap_or_else(|| road_type_default_speed_kph(edge.road_type));
    normalized_speed_kph(options.top_speed_kph)
        .map(|top_speed| selected.min(top_speed))
        .unwrap_or(selected)
        .max(1.0)
}

pub fn selected_vehicle_speed_source(
    edge: &RoadEdge,
    info: &SharedEdgeInfo,
    options: &RouteCostingOptions,
) -> RouteSpeedSource {
    if normalized_speed_kph(options.fixed_speed_kph).is_some() {
        return RouteSpeedSource::Fixed;
    }
    if active_conditional_maxspeed_kph(&info.conditional_restrictions, options).is_some() {
        return RouteSpeedSource::Conditional;
    }
    let inputs = EdgeCostInputs::from_parts(edge, info, EdgeCostClasses::default());
    match selected_vehicle_speed_source_and_kph(&inputs, options.speed_preference) {
        Some((source, _)) => source,
        None => RouteSpeedSource::Default,
    }
}

pub fn selected_vehicle_speed_kph(
    edge: &EdgeCostInputs<'_>,
    preference: RouteSpeedPreference,
) -> Option<f64> {
    selected_vehicle_speed_source_and_kph(edge, preference).map(|(_, speed)| speed)
}

pub fn selected_vehicle_speed_source_and_kph(
    edge: &EdgeCostInputs<'_>,
    preference: RouteSpeedPreference,
) -> Option<(RouteSpeedSource, f64)> {
    let posted = positive_speed(edge.maxspeed_kph.map(f64::from));
    let inferred = positive_speed(edge.inferred_speed_kph.map(f64::from));
    let free_flow = positive_speed(edge.free_flow_speed_kph.map(f64::from));
    let constrained = positive_speed(edge.constrained_speed_kph.map(f64::from));

    match preference {
        RouteSpeedPreference::PostedOrInferred => posted
            .map(|speed| (RouteSpeedSource::Posted, speed))
            .or_else(|| inferred.map(|speed| (RouteSpeedSource::Inferred, speed))),
        RouteSpeedPreference::Posted => posted.map(|speed| (RouteSpeedSource::Posted, speed)),
        RouteSpeedPreference::Inferred => inferred.map(|speed| (RouteSpeedSource::Inferred, speed)),
        RouteSpeedPreference::FreeFlow => {
            free_flow.map(|speed| (RouteSpeedSource::FreeFlow, speed))
        }
        RouteSpeedPreference::Constrained => {
            constrained.map(|speed| (RouteSpeedSource::Constrained, speed))
        }
        RouteSpeedPreference::RoadTypeDefault => None,
    }
}

pub fn positive_speed(speed: Option<f64>) -> Option<f64> {
    speed.filter(|value| value.is_finite() && *value > 0.0)
}

pub fn road_type_default_speed_kph(road_type: RoadType) -> f64 {
    match road_type {
        RoadType::Motorway => 90.0,
        RoadType::Primary => 75.0,
        RoadType::Secondary => 60.0,
        RoadType::Tertiary => 50.0,
        RoadType::Residential => 35.0,
        RoadType::Track => 18.0,
        RoadType::Path => 8.0,
        RoadType::Other => 30.0,
    }
}

pub fn wheeled_surface_speed_factor(surface: SurfaceCostClass, has_ford: bool) -> f64 {
    let mut factor = match surface {
        SurfaceCostClass::Paved => 1.0,
        SurfaceCostClass::Gravel => 0.75,
        SurfaceCostClass::Dirt => 0.55,
        SurfaceCostClass::Mud => 0.25,
        SurfaceCostClass::Sand => 0.3,
        SurfaceCostClass::Cobblestone => 0.65,
        SurfaceCostClass::Other => 1.0,
    };
    if has_ford {
        factor *= 0.65;
    }
    factor
}

pub fn tracked_surface_speed_factor(surface: SurfaceCostClass, has_ford: bool) -> f64 {
    let mut factor = match surface {
        SurfaceCostClass::Paved => 1.0,
        SurfaceCostClass::Gravel => 0.95,
        SurfaceCostClass::Dirt => 0.9,
        SurfaceCostClass::Mud => 0.55,
        SurfaceCostClass::Sand => 0.65,
        SurfaceCostClass::Cobblestone => 0.85,
        SurfaceCostClass::Other => 1.0,
    };
    if has_ford {
        factor *= 0.8;
    }
    factor
}

pub fn wheeled_tracktype_speed_factor(tracktype: TracktypeCostClass) -> f64 {
    match tracktype {
        TracktypeCostClass::Grade1 => 0.85,
        TracktypeCostClass::Grade2 => 0.7,
        TracktypeCostClass::Grade3 => 0.55,
        TracktypeCostClass::Grade4 => 0.4,
        TracktypeCostClass::Grade5 => 0.3,
        TracktypeCostClass::Other => 1.0,
    }
}

pub fn tracked_tracktype_speed_factor(tracktype: TracktypeCostClass) -> f64 {
    match tracktype {
        TracktypeCostClass::Grade1 => 1.0,
        TracktypeCostClass::Grade2 => 0.95,
        TracktypeCostClass::Grade3 => 0.85,
        TracktypeCostClass::Grade4 => 0.7,
        TracktypeCostClass::Grade5 => 0.55,
        TracktypeCostClass::Other => 1.0,
    }
}

pub fn profile_duration_s(edge: &EdgeCostInputs<'_>, speed_kph: f64) -> f64 {
    let speed_mps = speed_kph.max(1.0) * 1000.0 / 3600.0;
    f64::from(edge.distance_m).max(0.0) / speed_mps
}

pub fn walking_speed_kph(classes: EdgeCostClasses, has_ford: bool) -> f64 {
    // Valhalla's pedestrian default is 5.1 km/h.
    let mut speed = match classes.walkway {
        WalkwayCostClass::Steps => 2.8,
        WalkwayCostClass::Footpath | WalkwayCostClass::Other => 5.1,
        WalkwayCostClass::Track => 4.8,
    };
    speed *= pedestrian_surface_speed_factor(classes, has_ford);
    speed.clamp(1.5, ONFOOT_MAX_SPEED_KPH)
}

pub fn legged_speed_kph(classes: EdgeCostClasses, has_ford: bool) -> f64 {
    let mut speed = match classes.walkway {
        WalkwayCostClass::Steps => 3.2,
        WalkwayCostClass::Footpath => 6.0,
        WalkwayCostClass::Track => 6.5,
        WalkwayCostClass::Other => 5.8,
    };
    speed *= pedestrian_surface_speed_factor(classes, has_ford);
    speed.clamp(2.0, LEGGED_MAX_SPEED_KPH)
}

pub fn pedestrian_surface_speed_factor(classes: EdgeCostClasses, has_ford: bool) -> f64 {
    let mut factor = 1.0;
    factor *= match classes.surface {
        SurfaceCostClass::Gravel => 0.95,
        SurfaceCostClass::Dirt => 0.9,
        SurfaceCostClass::Mud => 0.65,
        SurfaceCostClass::Sand => 0.7,
        SurfaceCostClass::Cobblestone => 0.9,
        SurfaceCostClass::Paved | SurfaceCostClass::Other => 1.0,
    };
    factor *= match classes.smoothness {
        SmoothnessCostClass::Bad => 0.85,
        SmoothnessCostClass::VeryBad => 0.7,
        SmoothnessCostClass::Horrible => 0.5,
        SmoothnessCostClass::Good
        | SmoothnessCostClass::Intermediate
        | SmoothnessCostClass::Other => 1.0,
    };
    if has_ford {
        factor *= 0.7;
    }
    factor
}

pub fn avoid_track_path_factor(road_type: RoadType, options: &RouteCostingOptions) -> f64 {
    match road_type {
        RoadType::Track => 1.0 + bounded(options.avoid_tracks) * 4.0,
        RoadType::Path => 1.0 + bounded(options.avoid_paths) * 4.0,
        _ => 1.0,
    }
}

pub fn avoid_motorway_factor(road_type: RoadType, options: &RouteCostingOptions) -> f64 {
    match road_type {
        RoadType::Motorway => 1.0 + bounded(options.avoid_motorways) * 8.0,
        _ => 1.0,
    }
}

pub fn surface_factor(surface: SurfaceCostClass) -> f64 {
    match surface {
        SurfaceCostClass::Paved => 0.95,
        SurfaceCostClass::Gravel => 1.15,
        SurfaceCostClass::Dirt => 1.35,
        SurfaceCostClass::Mud => 2.2,
        SurfaceCostClass::Sand => 2.0,
        SurfaceCostClass::Cobblestone => 1.2,
        SurfaceCostClass::Other => 1.0,
    }
}

pub fn prefer_paved_surface_factor(
    surface: SurfaceCostClass,
    options: &RouteCostingOptions,
) -> f64 {
    let preference = bounded(options.prefer_paved);
    if preference <= f64::EPSILON {
        return 1.0;
    }

    match surface {
        SurfaceCostClass::Paved => 1.0 - preference * 0.08,
        SurfaceCostClass::Cobblestone => 1.0 + preference * 0.25,
        SurfaceCostClass::Gravel => 1.0 + preference * 0.6,
        SurfaceCostClass::Dirt => 1.0 + preference * 1.2,
        SurfaceCostClass::Mud => 1.0 + preference * 2.2,
        SurfaceCostClass::Sand => 1.0 + preference * 1.8,
        SurfaceCostClass::Other => 1.0,
    }
}

pub fn tracktype_factor(tracktype: TracktypeCostClass) -> f64 {
    match tracktype {
        TracktypeCostClass::Grade1 => 0.95,
        TracktypeCostClass::Grade2 => 1.05,
        TracktypeCostClass::Grade3 => 1.2,
        TracktypeCostClass::Grade4 => 1.45,
        TracktypeCostClass::Grade5 => 1.8,
        TracktypeCostClass::Other => 1.0,
    }
}

pub fn smoothness_factor(smoothness: SmoothnessCostClass) -> f64 {
    match smoothness {
        SmoothnessCostClass::Good => 0.95,
        SmoothnessCostClass::Intermediate => 1.1,
        SmoothnessCostClass::Bad => 1.3,
        SmoothnessCostClass::VeryBad => 1.55,
        SmoothnessCostClass::Horrible => 2.0,
        SmoothnessCostClass::Other => 1.0,
    }
}

pub fn bridge_tunnel_factor(is_tunnel: bool) -> f64 {
    let mut factor = 1.0;
    if is_tunnel {
        factor *= 1.05;
    }
    factor
}

pub fn bounded(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub fn heading_delta(a: u16, b: u16) -> u16 {
    let raw = a.abs_diff(b);
    raw.min(360 - raw)
}
