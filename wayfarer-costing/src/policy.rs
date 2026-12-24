//! Per-profile speed and road-type policies.

use wayfarer_package::{MobilityProfile, RoadType};

use crate::{
    EMERGENCY_MAX_SPEED_KPH, EdgeCostClasses, EdgeCostFlags, EdgeCostInputs, GradeSpeeds,
    RouteCostingOptions, SidewalkClass, TRACKED_MAX_SPEED_KPH, WHEELED_MAX_SPEED_KPH,
    WalkwayCostClass, avoid_motorway_factor, avoid_track_path_factor, bicycle_cost_factor,
    bicycle_duration_s, bicycle_hill_factor, bounded, legged_speed_kph, profile_duration_s,
    tracked_surface_speed_factor, tracked_tracktype_speed_factor, truck_cost_factor,
    truck_duration_s, vehicle_base_speed_kph, walking_speed_kph, walking_time_factor,
    wheeled_surface_speed_factor, wheeled_tracktype_speed_factor,
};

#[derive(Debug, Clone, Copy)]
pub enum ProfilePolicy {
    Wheeled(WheeledPolicy),
    Tracked(TrackedPolicy),
    Emergency(EmergencyPolicy),
    OnFoot(OnFootPolicy),
    Legged(LeggedPolicy),
    Bicycle(BicyclePolicy),
    Truck(TruckPolicy),
}

impl ProfilePolicy {
    #[allow(deprecated)]
    pub(crate) fn from_profile(profile: MobilityProfile) -> Self {
        match profile {
            MobilityProfile::Default | MobilityProfile::Wheeled => Self::Wheeled(WheeledPolicy),
            MobilityProfile::Tracked => Self::Tracked(TrackedPolicy),
            MobilityProfile::Emergency => Self::Emergency(EmergencyPolicy),
            MobilityProfile::OnFoot => Self::OnFoot(OnFootPolicy),
            MobilityProfile::Legged => Self::Legged(LeggedPolicy),
            MobilityProfile::Bicycle => Self::Bicycle(BicyclePolicy),
            MobilityProfile::Truck => Self::Truck(TruckPolicy),
        }
    }

    pub(crate) fn mobility_mode_mask(self) -> u32 {
        match self {
            Self::Wheeled(_) => MobilityProfile::Wheeled.mobility_mode_mask(),
            Self::Tracked(_) => MobilityProfile::Tracked.mobility_mode_mask(),
            Self::Emergency(_) => MobilityProfile::Emergency.mobility_mode_mask(),
            Self::OnFoot(_) => MobilityProfile::OnFoot.mobility_mode_mask(),
            Self::Legged(_) => MobilityProfile::Legged.mobility_mode_mask(),
            Self::Bicycle(_) => MobilityProfile::Bicycle.mobility_mode_mask(),
            Self::Truck(_) => MobilityProfile::Truck.mobility_mode_mask(),
        }
    }

    /// The profile's preference for the edge (its road class, and for
    /// bicycles its cycle infrastructure), a factor on its time.
    pub(crate) fn road_type_cost_factor(
        self,
        edge: &EdgeCostInputs<'_>,
        options: &RouteCostingOptions,
    ) -> f64 {
        let (road_type, classes) = (edge.road_type, edge.classes);
        match self {
            Self::Wheeled(policy) => policy.road_type_cost_factor(road_type, options),
            Self::Tracked(policy) => policy.road_type_cost_factor(road_type, options),
            Self::Emergency(policy) => policy.road_type_cost_factor(road_type, options),
            Self::OnFoot(policy) => policy.road_type_cost_factor(road_type, classes, options),
            Self::Legged(policy) => policy.road_type_cost_factor(road_type, options),
            Self::Bicycle(_) => {
                let hills = edge.elevation.map_or(1.0, |elevation| {
                    bicycle_hill_factor(
                        f64::from(edge.distance_m),
                        &elevation,
                        options.bicycle.use_hills,
                    )
                });
                bicycle_cost_factor(edge, options)
                    * hills
                    * avoid_track_path_factor(road_type, options)
                    * avoid_motorway_factor(road_type, options)
            }
            Self::Truck(_) => {
                truck_cost_factor(edge)
                    * avoid_track_path_factor(road_type, options)
                    * avoid_motorway_factor(road_type, options)
            }
        }
    }

    pub(crate) fn edge_duration_s(
        self,
        edge: &EdgeCostInputs<'_>,
        options: &RouteCostingOptions,
        grades: &GradeSpeeds,
    ) -> f64 {
        match self {
            Self::Wheeled(policy) => policy.edge_duration_s(edge, options),
            Self::Tracked(policy) => policy.edge_duration_s(edge, options),
            Self::Emergency(policy) => policy.edge_duration_s(edge, options),
            Self::OnFoot(policy) => policy.edge_duration_s(edge),
            Self::Legged(policy) => policy.edge_duration_s(edge),
            Self::Bicycle(_) => bicycle_duration_s(edge, options, grades),
            Self::Truck(_) => truck_duration_s(edge, options, grades),
        }
    }

    /// The motor vehicles: what `motor_vehicle` access keys bind, and
    /// whose destination-only access values apply.
    pub(crate) fn is_vehicle_like(self) -> bool {
        matches!(
            self,
            Self::Wheeled(_) | Self::Tracked(_) | Self::Emergency(_) | Self::Truck(_)
        )
    }

    pub(crate) fn is_pedestrian_like(self) -> bool {
        matches!(self, Self::OnFoot(_) | Self::Legged(_))
    }
}

/// The bicycle profile (see the `vehicles` module).
#[derive(Debug, Clone, Copy)]
pub struct BicyclePolicy;

/// The truck profile (see the `vehicles` module).
#[derive(Debug, Clone, Copy)]
pub struct TruckPolicy;

#[derive(Debug, Clone, Copy)]
pub struct WheeledPolicy;

impl WheeledPolicy {
    /// Close to driving time, as in Valhalla's auto costing: a mild
    /// preference for the main network (residential also carries
    /// unclassified rural roads and service roads), tracks and paths kept
    /// for when nothing else connects.
    fn road_type_cost_factor(self, road_type: RoadType, options: &RouteCostingOptions) -> f64 {
        let base = match road_type {
            RoadType::Motorway | RoadType::Primary => 1.0,
            RoadType::Secondary => 1.05,
            RoadType::Tertiary => 1.1,
            RoadType::Residential => 1.2,
            RoadType::Other => 1.5,
            RoadType::Track => 8.0,
            RoadType::Path => 24.0,
        };
        base * avoid_track_path_factor(road_type, options)
            * avoid_motorway_factor(road_type, options)
    }

    fn edge_duration_s(self, edge: &EdgeCostInputs<'_>, options: &RouteCostingOptions) -> f64 {
        let speed_kph = vehicle_base_speed_kph(edge, options)
            * wheeled_surface_speed_factor(edge.classes.surface, edge.has_ford())
            * wheeled_tracktype_speed_factor(edge.classes.tracktype);
        profile_duration_s(edge, speed_kph.clamp(3.0, WHEELED_MAX_SPEED_KPH))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TrackedPolicy;

impl TrackedPolicy {
    fn road_type_cost_factor(self, road_type: RoadType, options: &RouteCostingOptions) -> f64 {
        let base = match road_type {
            RoadType::Track => 0.15,
            RoadType::Path => 0.8,
            _ => 1.0,
        };
        RoadTypeCost::vehicle_base(road_type)
            * base
            * avoid_track_path_factor(road_type, options)
            * avoid_motorway_factor(road_type, options)
    }

    fn edge_duration_s(self, edge: &EdgeCostInputs<'_>, options: &RouteCostingOptions) -> f64 {
        let terrain_speed = match edge.road_type {
            RoadType::Track => 30.0,
            RoadType::Path => 16.0,
            RoadType::Residential | RoadType::Other => 32.0,
            RoadType::Tertiary => 36.0,
            RoadType::Motorway | RoadType::Primary | RoadType::Secondary => 42.0,
        };
        let base = vehicle_base_speed_kph(edge, options).min(terrain_speed);
        let speed_kph = base
            * tracked_surface_speed_factor(edge.classes.surface, edge.has_ford())
            * tracked_tracktype_speed_factor(edge.classes.tracktype);
        profile_duration_s(edge, speed_kph.clamp(4.0, TRACKED_MAX_SPEED_KPH))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EmergencyPolicy;

impl EmergencyPolicy {
    fn road_type_cost_factor(self, road_type: RoadType, options: &RouteCostingOptions) -> f64 {
        let normal_profile = match road_type {
            RoadType::Track => 1.2,
            RoadType::Path => 2.5,
            _ => 1.0,
        };
        let override_strength = bounded(options.emergency_override_strength);
        let road_base = road_type.cost_factor() as f64;
        let override_profile = if road_base > f64::EPSILON {
            1.0 / road_base
        } else {
            1.0
        };
        let profile =
            normal_profile * (1.0 - override_strength) + override_profile * override_strength;
        RoadTypeCost::vehicle_base(road_type)
            * profile
            * avoid_track_path_factor(road_type, options)
            * avoid_motorway_factor(road_type, options)
    }

    fn edge_duration_s(self, edge: &EdgeCostInputs<'_>, options: &RouteCostingOptions) -> f64 {
        let override_strength = bounded(options.emergency_override_strength);
        let classes = edge.classes;
        let wheeled_speed = vehicle_base_speed_kph(edge, options)
            * wheeled_surface_speed_factor(classes.surface, edge.has_ford())
            * wheeled_tracktype_speed_factor(classes.tracktype)
            * 1.15;
        let tracked_speed = match edge.road_type {
            RoadType::Track => 32.0,
            RoadType::Path => 18.0,
            _ => vehicle_base_speed_kph(edge, options).min(48.0),
        } * tracked_surface_speed_factor(classes.surface, edge.has_ford())
            * tracked_tracktype_speed_factor(classes.tracktype);
        let speed_kph =
            wheeled_speed * (1.0 - override_strength) + tracked_speed * override_strength;
        profile_duration_s(edge, speed_kph.clamp(5.0, EMERGENCY_MAX_SPEED_KPH))
    }
}

/// A walking profile's time on an edge: its flat time at `speed_kph`, times
/// [`walking_time_factor`] where the edge has elevation (not on a ferry). On
/// steps, whose flat speed is that of climbing a stair, the longer of that
/// time and a footpath's on the slope. Never less than the flat time.
fn walked_duration_s(
    edge: &EdgeCostInputs<'_>,
    speed_kph: fn(EdgeCostClasses, bool) -> f64,
) -> f64 {
    let flat_s = profile_duration_s(edge, speed_kph(edge.classes, edge.has_ford()));
    let Some(elevation) = edge
        .elevation
        .as_ref()
        .filter(|_| !edge.flags.has(EdgeCostFlags::FERRY))
    else {
        return flat_s;
    };
    let factor = walking_time_factor(f64::from(edge.distance_m), elevation);
    if edge.classes.walkway == WalkwayCostClass::Steps {
        let footpath = EdgeCostClasses {
            walkway: WalkwayCostClass::Footpath,
            ..edge.classes
        };
        let path_s = profile_duration_s(edge, speed_kph(footpath, edge.has_ford()));
        flat_s.max(path_s * factor)
    } else {
        flat_s * factor
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OnFootPolicy;

impl OnFootPolicy {
    /// Close to walking time, as in Valhalla's pedestrian costing: a mild
    /// preference against main roads, none where they are tagged with a
    /// sidewalk, and a stronger one where the sidewalk is mapped as its own
    /// way (`sidewalk=separate`), which then carries the walk.
    fn road_type_cost_factor(
        self,
        road_type: RoadType,
        classes: EdgeCostClasses,
        options: &RouteCostingOptions,
    ) -> f64 {
        let base = match road_type {
            RoadType::Motorway => 12.0,
            RoadType::Primary | RoadType::Secondary => match classes.sidewalk {
                SidewalkClass::Left | SidewalkClass::Right | SidewalkClass::Both => 1.0,
                SidewalkClass::Separate => 1.3,
                SidewalkClass::None | SidewalkClass::Other => 1.1,
            },
            RoadType::Tertiary => match classes.sidewalk {
                SidewalkClass::Separate => 1.2,
                _ => 1.05,
            },
            RoadType::Residential | RoadType::Other | RoadType::Track | RoadType::Path => 1.0,
        };
        base * avoid_track_path_factor(road_type, options)
            * avoid_motorway_factor(road_type, options)
    }

    fn edge_duration_s(self, edge: &EdgeCostInputs<'_>) -> f64 {
        walked_duration_s(edge, walking_speed_kph)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LeggedPolicy;

impl LeggedPolicy {
    fn road_type_cost_factor(self, road_type: RoadType, options: &RouteCostingOptions) -> f64 {
        let base = match road_type {
            RoadType::Motorway => 10.0,
            RoadType::Primary | RoadType::Secondary => 2.0,
            RoadType::Tertiary => 1.5,
            RoadType::Residential | RoadType::Other => 0.9,
            RoadType::Track | RoadType::Path => 0.45,
        };
        base * avoid_track_path_factor(road_type, options)
            * avoid_motorway_factor(road_type, options)
    }

    fn edge_duration_s(self, edge: &EdgeCostInputs<'_>) -> f64 {
        walked_duration_s(edge, legged_speed_kph)
    }
}

pub struct RoadTypeCost;

impl RoadTypeCost {
    fn vehicle_base(road_type: RoadType) -> f64 {
        road_type.cost_factor() as f64
    }
}
