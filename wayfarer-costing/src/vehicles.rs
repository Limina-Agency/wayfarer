//! The bicycle and truck profiles: their request options, the attributes
//! they read beyond the cost classes (the `bicycle` and `truck` attribute
//! groups), and their speed, preference and limit models.
//!
//! # Bicycle
//!
//! - **Speed** is the rider's cruising speed on smooth asphalt
//!   ([`BicycleOptions::cycling_speed_kph`], by default that of the
//!   [`BicycleType`]) times factors for the surface, smoothness, track grade
//!   and mountain-bike scale, each by bicycle type (a road bike slows far
//!   more on gravel than a mountain bike). Steps are carried at 2 km/h,
//!   `bicycle=dismount` stretches pushed at walking pace, and ferries move
//!   at their own speed.
//! - **Preference** ([`bicycle_cost_factor`]) is time times a factor: the
//!   traffic stress of riding with cars on a road of its class, scaled by
//!   [`BicycleOptions::use_roads`] and reduced by a cycle lane, track or
//!   shoulder in the direction of travel; dedicated cycleways and cycle
//!   route networks are preferred, ways shared with walkers mildly avoided,
//!   and `bicycle=use_sidepath` (a parallel cycleway is mandatory) strongly.
//!
//! # Truck
//!
//! - **Speed** is the car's (posted or inferred speed, surface and track
//!   grade), capped by `maxspeed:hgv` where tagged, by a cap per road class
//!   and by [`TRUCK_MAX_SPEED_KPH`].
//! - **Preference** keeps trucks on the main network: residential streets,
//!   service roads and tracks cost more, the designated truck network
//!   (`hgv=designated`) a little less.
//! - **Limits** ([`truck_exceeds_limits`]) are hard gates: the vehicle's
//!   height, width, length, weight and axle load against the way's
//!   `maxheight`, `maxwidth` (and a physical `width` below the vehicle's),
//!   `maxlength`, `maxweight` and `maxaxleload`; its dangerous goods against
//!   the way's `hazmat` denials and ADR tunnel categories.

use serde::{Deserialize, Serialize};
use wayfarer_package::{
    BicycleNetwork, CycleLane, Hazmat, RoadType, SharedEdgeInfo, TraversalDirection,
};

use crate::{
    EdgeCostClasses, EdgeCostFlags, EdgeCostInputs, MtbScaleClass, RouteCostingOptions,
    SmoothnessCostClass, SurfaceCostClass, TracktypeCostClass, WalkwayCostClass, bounded,
    profile_duration_s, vehicle_base_speed_kph, wheeled_surface_speed_factor,
    wheeled_tracktype_speed_factor,
};

/// The fastest a bicycle's [`BicycleOptions::cycling_speed_kph`] may be.
pub const BICYCLE_MAX_SPEED_KPH: f64 = 60.0;
/// The fastest a truck is costed at, whatever the road allows.
pub const TRUCK_MAX_SPEED_KPH: f64 = 90.0;
/// Pushing a bicycle (`bicycle=dismount`).
pub const BICYCLE_PUSH_SPEED_KPH: f64 = 5.0;
/// Carrying a bicycle up or down steps.
pub const BICYCLE_CARRY_SPEED_KPH: f64 = 2.0;

/// The kind of bicycle, which sets the default cruising speed and how much
/// rough surfaces slow it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BicycleType {
    /// A road bike: 25 km/h, slow on anything unpaved.
    Road,
    /// A hybrid or trekking bike: 18 km/h.
    #[default]
    Hybrid,
    /// A city bike: 16 km/h, upright and heavy.
    City,
    /// A mountain bike: 16 km/h, at home on tracks and trails.
    Mountain,
}

impl BicycleType {
    /// The cruising speed on smooth asphalt, km/h.
    pub fn default_speed_kph(self) -> f64 {
        match self {
            Self::Road => 25.0,
            Self::Hybrid => 18.0,
            Self::City => 16.0,
            Self::Mountain => 16.0,
        }
    }
}

/// The bicycle profile's request options.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct BicycleOptions {
    #[serde(default)]
    pub bicycle_type: BicycleType,
    /// Cruising speed on smooth asphalt, km/h (`None`: the bicycle type's).
    #[serde(default)]
    pub cycling_speed_kph: Option<f64>,
    /// Willingness to ride with cars, 0 to 1 (as Valhalla's `use_roads`):
    /// 0 keeps to cycleways and quiet streets at almost any detour, 1 takes
    /// main roads as readily as anything else. Default 0.5.
    #[serde(default = "default_use_roads")]
    pub use_roads: f64,
    /// Willingness to climb, 0 to 1 (as Valhalla's `use_hills`): below 1 a
    /// climb costs more than its time (`crate::bicycle_hill_factor`), so 0
    /// takes long flat detours and 1 minds hills only for the time they
    /// take. Default 0.5. Read only on packages with elevation; any other
    /// value needs one.
    #[serde(default = "default_use_hills")]
    pub use_hills: f64,
    /// The steepest climb allowed over any 100 m, in per cent: steeper edges
    /// are closed. Needs a package with elevation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_grade_pct: Option<f64>,
}

wayfarer_package::with_setters!(BicycleOptions {
    with_bicycle_type(bicycle_type: BicycleType),
    with_cycling_speed_kph(cycling_speed_kph: Some(f64)),
    with_use_roads(use_roads: f64),
    with_use_hills(use_hills: f64),
    with_max_grade_pct(max_grade_pct: Some(f64)),
});

fn default_use_roads() -> f64 {
    0.5
}

fn default_use_hills() -> f64 {
    0.5
}

/// A grade limit as given, `None` when it is not a number; at least 0.
fn normalized_grade_pct(value: Option<f64>) -> Option<f64> {
    value
        .filter(|value| value.is_finite())
        .map(|value| value.max(0.0))
}

impl Default for BicycleOptions {
    fn default() -> Self {
        Self {
            bicycle_type: BicycleType::default(),
            cycling_speed_kph: None,
            use_roads: default_use_roads(),
            use_hills: default_use_hills(),
            max_grade_pct: None,
        }
    }
}

impl BicycleOptions {
    pub fn normalized(self) -> Self {
        Self {
            bicycle_type: self.bicycle_type,
            cycling_speed_kph: self
                .cycling_speed_kph
                .filter(|speed| speed.is_finite() && *speed > 0.0)
                .map(|speed| speed.clamp(5.0, BICYCLE_MAX_SPEED_KPH)),
            use_roads: if self.use_roads.is_finite() {
                bounded(self.use_roads)
            } else {
                default_use_roads()
            },
            use_hills: if self.use_hills.is_finite() {
                bounded(self.use_hills)
            } else {
                default_use_hills()
            },
            max_grade_pct: normalized_grade_pct(self.max_grade_pct),
        }
    }

    /// Whether the options read grades beyond time (a hill preference other
    /// than the default, or a grade limit), which needs elevation.
    pub fn needs_elevation(&self) -> bool {
        self.use_hills != default_use_hills() || self.max_grade_pct.is_some()
    }

    /// The cruising speed on smooth asphalt, km/h.
    pub fn cruising_speed_kph(&self) -> f64 {
        self.cycling_speed_kph
            .unwrap_or_else(|| self.bicycle_type.default_speed_kph())
    }
}

/// An ADR tunnel restriction code of a dangerous load: the tunnel
/// categories it may not pass are its own and every stricter one (a code-C
/// load is denied in tunnels of categories C, D and E).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum AdrTunnelCode {
    B,
    C,
    D,
    E,
}

/// The dangerous goods a truck carries, as [`Hazmat`] bits: any load at all
/// ([`Hazmat::ALL`], denied by `hazmat=no`), and the classes a way may deny
/// separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HazmatClass {
    /// Dangerous goods of no class listed here.
    General,
    /// Goods that pollute water (`hazmat:water`).
    Water,
    Explosive,
    Flammable,
    Gas,
}

impl HazmatClass {
    fn bit(self) -> u16 {
        match self {
            Self::General => 0,
            Self::Water => Hazmat::WATER,
            Self::Explosive => Hazmat::EXPLOSIVE,
            Self::Flammable => Hazmat::FLAMMABLE,
            Self::Gas => Hazmat::GAS,
        }
    }
}

/// The truck profile's request options: the vehicle's dimensions, weights
/// and load. The defaults are a 40 t articulated lorry.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct TruckOptions {
    /// Height in metres (default 4.0).
    #[serde(default = "default_height_m")]
    pub height_m: f64,
    /// Width in metres (default 2.55).
    #[serde(default = "default_width_m")]
    pub width_m: f64,
    /// Length in metres (default 16.5).
    #[serde(default = "default_length_m")]
    pub length_m: f64,
    /// Gross weight in tonnes (default 40).
    #[serde(default = "default_weight_t")]
    pub weight_t: f64,
    /// Heaviest axle load in tonnes (default 11.5).
    #[serde(default = "default_axle_load_t")]
    pub axle_load_t: f64,
    /// The dangerous goods carried, as [`Hazmat`] bits (bit 0, any load,
    /// whenever some class is carried). Built from a list of
    /// [`HazmatClass`] names.
    #[serde(default, with = "hazmat_load")]
    #[cfg_attr(feature = "schema", schemars(with = "Vec<HazmatClass>"))]
    pub hazmat: u16,
    /// The load's ADR tunnel restriction code, if it has one.
    #[serde(default)]
    pub adr_tunnel_code: Option<AdrTunnelCode>,
    /// Engine power in kW (default 280), which with the weight sets the
    /// speed it holds on climbs (on packages with elevation).
    #[serde(default = "default_power_kw")]
    pub power_kw: f64,
    /// The steepest grade allowed over any 100 m, up or down, in per cent:
    /// steeper edges are closed. Needs a package with elevation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_grade_pct: Option<f64>,
}

wayfarer_package::with_setters!(TruckOptions {
    with_height_m(height_m: f64),
    with_width_m(width_m: f64),
    with_length_m(length_m: f64),
    with_weight_t(weight_t: f64),
    with_axle_load_t(axle_load_t: f64),
    with_hazmat(hazmat: u16),
    with_adr_tunnel_code(adr_tunnel_code: Some(AdrTunnelCode)),
    with_power_kw(power_kw: f64),
    with_max_grade_pct(max_grade_pct: Some(f64)),
});

fn default_height_m() -> f64 {
    4.0
}
fn default_width_m() -> f64 {
    2.55
}
fn default_length_m() -> f64 {
    16.5
}
fn default_weight_t() -> f64 {
    40.0
}
fn default_axle_load_t() -> f64 {
    11.5
}
fn default_power_kw() -> f64 {
    280.0
}

impl Default for TruckOptions {
    fn default() -> Self {
        Self {
            height_m: default_height_m(),
            width_m: default_width_m(),
            length_m: default_length_m(),
            weight_t: default_weight_t(),
            axle_load_t: default_axle_load_t(),
            hazmat: 0,
            adr_tunnel_code: None,
            power_kw: default_power_kw(),
            max_grade_pct: None,
        }
    }
}

impl TruckOptions {
    pub fn normalized(self) -> Self {
        let measure = |value: f64, default: f64, max: f64| {
            if value.is_finite() && value > 0.0 {
                value.min(max)
            } else {
                default
            }
        };
        Self {
            height_m: measure(self.height_m, default_height_m(), 10.0),
            width_m: measure(self.width_m, default_width_m(), 10.0),
            length_m: measure(self.length_m, default_length_m(), 60.0),
            weight_t: measure(self.weight_t, default_weight_t(), 400.0),
            axle_load_t: measure(self.axle_load_t, default_axle_load_t(), 100.0),
            hazmat: self.hazmat,
            adr_tunnel_code: self.adr_tunnel_code,
            power_kw: measure(self.power_kw, default_power_kw(), 2000.0).max(20.0),
            max_grade_pct: normalized_grade_pct(self.max_grade_pct),
        }
    }

    /// Whether the options set a grade limit, which needs elevation.
    pub fn needs_elevation(&self) -> bool {
        self.max_grade_pct.is_some()
    }

    /// The [`Hazmat`] bits of the ways the load may not use.
    pub fn denied_by(&self) -> u16 {
        let mut denied = self.hazmat;
        if let Some(code) = self.adr_tunnel_code {
            denied |= Hazmat::ALL;
            for (category, bit) in [
                (AdrTunnelCode::B, Hazmat::ADR_B),
                (AdrTunnelCode::C, Hazmat::ADR_C),
                (AdrTunnelCode::D, Hazmat::ADR_D),
                (AdrTunnelCode::E, Hazmat::ADR_E),
            ] {
                if category >= code {
                    denied |= bit;
                }
            }
        }
        denied
    }
}

mod hazmat_load {
    use super::HazmatClass;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use wayfarer_package::Hazmat;

    const CLASSES: [HazmatClass; 5] = [
        HazmatClass::General,
        HazmatClass::Water,
        HazmatClass::Explosive,
        HazmatClass::Flammable,
        HazmatClass::Gas,
    ];

    pub fn serialize<S: Serializer>(bits: &u16, serializer: S) -> Result<S::Ok, S::Error> {
        let classes = CLASSES
            .iter()
            .filter(|class| match class.bit() {
                0 => *bits == Hazmat::ALL,
                bit => bits & bit != 0,
            })
            .copied()
            .collect::<Vec<_>>();
        classes.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
        let classes = Vec::<HazmatClass>::deserialize(deserializer)?;
        Ok(classes
            .iter()
            .fold(0u16, |bits, class| bits | Hazmat::ALL | class.bit()))
    }
}

/// What the bicycle and truck profiles read about an edge beyond its cost
/// classes, in its direction of travel: the `bicycle` and `truck`
/// attribute groups, `maxspeed:hgv` and the way's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProfileEdgeAttrs {
    /// The cycle lane along the direction of travel.
    pub cycle_lane: CycleLane,
    /// A paved shoulder on the side traffic in this direction keeps to.
    pub shoulder: bool,
    /// [`BicycleNetwork`] bits.
    pub bicycle_network: u8,
    pub bicycle_dismount: bool,
    pub bicycle_use_sidepath: bool,
    /// `hgv=designated`.
    pub hgv_designated: bool,
    /// `maxspeed:hgv`, km/h.
    pub hgv_maxspeed_kph: Option<u16>,
    pub max_height_cm: Option<u16>,
    pub max_width_cm: Option<u16>,
    /// The way's physical width (`width`).
    pub physical_width_cm: Option<u16>,
    pub max_length_cm: Option<u16>,
    pub max_weight_kg: Option<u32>,
    pub max_axle_load_kg: Option<u32>,
    /// [`Hazmat`] bits the way denies.
    pub hazmat_denied: u16,
}

impl ProfileEdgeAttrs {
    /// The attributes of a shared info for travel in `direction`.
    pub fn from_shared_info(info: &SharedEdgeInfo, direction: TraversalDirection) -> Self {
        let forward = direction == TraversalDirection::Forward;
        Self {
            cycle_lane: if forward {
                info.cycle_lane_forward
            } else {
                info.cycle_lane_backward
            },
            shoulder: if forward {
                info.has_shoulder_forward
            } else {
                info.has_shoulder_backward
            },
            bicycle_network: info.bicycle_network,
            bicycle_dismount: info.bicycle_dismount,
            bicycle_use_sidepath: info.bicycle_use_sidepath,
            hgv_designated: info.hgv.as_deref().map(str::trim) == Some("designated"),
            hgv_maxspeed_kph: info
                .hgv_maxspeed_kph
                .filter(|speed| speed.is_finite() && *speed > 0.0)
                .map(|speed| speed.round().min(f32::from(u16::MAX)) as u16),
            max_height_cm: info.max_height_cm,
            max_width_cm: info.max_width_cm,
            physical_width_cm: info.physical_width_cm,
            max_length_cm: info.max_length_cm,
            max_weight_kg: info.max_weight_kg,
            max_axle_load_kg: info.max_axle_load_kg,
            hazmat_denied: info.hazmat_denied,
        }
    }
}

/// The bicycle's speed on an edge, km/h (before grades).
pub fn bicycle_speed_kph(edge: &EdgeCostInputs<'_>, options: &RouteCostingOptions) -> f64 {
    if edge.flags.has(EdgeCostFlags::FERRY) {
        return vehicle_base_speed_kph(edge, options);
    }
    if edge.classes.walkway == WalkwayCostClass::Steps {
        return BICYCLE_CARRY_SPEED_KPH;
    }
    if edge.profile_attrs.bicycle_dismount {
        return BICYCLE_PUSH_SPEED_KPH;
    }
    let bicycle = options.bicycle;
    let speed = bicycle.cruising_speed_kph()
        * bicycle_surface_factor(bicycle.bicycle_type, edge.classes, edge.road_type)
        * if edge.has_ford() { 0.5 } else { 1.0 };
    speed.clamp(BICYCLE_PUSH_SPEED_KPH, BICYCLE_MAX_SPEED_KPH)
}

/// How much the surface slows a bicycle of `kind`: surface, smoothness,
/// track grade and mountain-bike scale together. An untagged surface reads
/// as paved on streets and as compacted ground on tracks and paths.
pub fn bicycle_surface_factor(
    kind: BicycleType,
    classes: EdgeCostClasses,
    road_type: RoadType,
) -> f64 {
    use BicycleType as B;
    let rough_road = matches!(road_type, RoadType::Track | RoadType::Path);
    let surface = match classes.surface {
        SurfaceCostClass::Paved => 1.0,
        SurfaceCostClass::Other if !rough_road => 1.0,
        SurfaceCostClass::Other => match kind {
            B::Road => 0.55,
            B::Hybrid | B::City => 0.75,
            B::Mountain => 0.9,
        },
        SurfaceCostClass::Cobblestone => match kind {
            B::Road => 0.6,
            B::Hybrid | B::City => 0.75,
            B::Mountain => 0.8,
        },
        SurfaceCostClass::Gravel => match kind {
            B::Road => 0.5,
            B::Hybrid | B::City => 0.75,
            B::Mountain => 0.9,
        },
        SurfaceCostClass::Dirt => match kind {
            B::Road => 0.4,
            B::Hybrid | B::City => 0.6,
            B::Mountain => 0.85,
        },
        SurfaceCostClass::Mud => match kind {
            B::Road => 0.2,
            B::Hybrid | B::City => 0.3,
            B::Mountain => 0.5,
        },
        SurfaceCostClass::Sand => match kind {
            B::Road => 0.15,
            B::Hybrid | B::City => 0.25,
            B::Mountain => 0.4,
        },
    };
    let smoothness = match (classes.smoothness, kind) {
        (SmoothnessCostClass::Good | SmoothnessCostClass::Other, _) => 1.0,
        (SmoothnessCostClass::Intermediate, B::Road) => 0.8,
        (SmoothnessCostClass::Intermediate, _) => 0.95,
        (SmoothnessCostClass::Bad, B::Road) => 0.5,
        (SmoothnessCostClass::Bad, B::Mountain) => 0.85,
        (SmoothnessCostClass::Bad, _) => 0.7,
        (SmoothnessCostClass::VeryBad, B::Mountain) => 0.7,
        (SmoothnessCostClass::VeryBad, _) => 0.4,
        (SmoothnessCostClass::Horrible, B::Mountain) => 0.5,
        (SmoothnessCostClass::Horrible, _) => 0.25,
    };
    let tracktype = match (classes.tracktype, kind) {
        (TracktypeCostClass::Grade1 | TracktypeCostClass::Other, _) => 1.0,
        (TracktypeCostClass::Grade2, B::Mountain) => 0.95,
        (TracktypeCostClass::Grade2, _) => 0.85,
        (TracktypeCostClass::Grade3, B::Mountain) => 0.9,
        (TracktypeCostClass::Grade3, _) => 0.7,
        (TracktypeCostClass::Grade4, B::Mountain) => 0.8,
        (TracktypeCostClass::Grade4, _) => 0.55,
        (TracktypeCostClass::Grade5, B::Mountain) => 0.7,
        (TracktypeCostClass::Grade5, _) => 0.45,
    };
    let mtb = match (classes.mtb_scale, kind) {
        (MtbScaleClass::Other | MtbScaleClass::Scale0, _) => 1.0,
        (MtbScaleClass::Scale1, B::Mountain) => 0.9,
        (MtbScaleClass::Scale1, _) => 0.6,
        (MtbScaleClass::Scale2, B::Mountain) => 0.7,
        (MtbScaleClass::Scale2, _) => 0.35,
        (_, B::Mountain) => 0.4,
        (_, _) => 0.25,
    };
    surface * smoothness * tracktype * mtb
}

/// The bicycle's preference for an edge, on top of its time: the traffic
/// stress of its road class (scaled by `use_roads` and eased by cycle
/// infrastructure in the direction of travel), cycleways and cycle routes
/// preferred, shared footways and mandatory side paths avoided.
pub fn bicycle_cost_factor(edge: &EdgeCostInputs<'_>, options: &RouteCostingOptions) -> f64 {
    let attrs = &edge.profile_attrs;
    let path_class = edge.classes.path_class;
    use wayfarer_package::sar::SarPathClass as P;
    // The stress of riding in traffic on the road class.
    let road_stress = match edge.road_type {
        RoadType::Motorway => 3.0,
        RoadType::Primary => 1.5,
        RoadType::Secondary => 1.0,
        RoadType::Tertiary => 0.6,
        RoadType::Residential => 0.15,
        RoadType::Other => 0.2,
        RoadType::Track | RoadType::Path => 0.0,
    };
    let infrastructure = match attrs.cycle_lane {
        CycleLane::Track => 0.1,
        CycleLane::Lane => 0.4,
        CycleLane::Shared => 0.7,
        CycleLane::None | CycleLane::Separate => {
            if attrs.shoulder {
                0.7
            } else {
                1.0
            }
        }
    };
    let avoid_roads = 1.0 - bounded(options.bicycle.use_roads);
    let mut factor = 1.0 + road_stress * infrastructure * (0.25 + 2.0 * avoid_roads);
    factor *= match path_class {
        P::Cycleway => 0.85,
        P::Footway | P::Pedestrian => 1.2,
        P::Bridleway => 1.3,
        P::Path | P::None => 1.0,
    };
    if attrs.bicycle_network != 0 {
        factor *= if attrs.bicycle_network & BicycleNetwork::MOUNTAIN != 0
            && attrs.bicycle_network & !BicycleNetwork::MOUNTAIN == 0
        {
            if options.bicycle.bicycle_type == BicycleType::Mountain {
                0.85
            } else {
                1.0
            }
        } else {
            0.85
        };
    }
    if attrs.bicycle_use_sidepath {
        factor *= 3.0;
    }
    if attrs.bicycle_dismount {
        factor *= 1.5;
    }
    factor
}

/// The truck's speed on an edge, km/h.
pub fn truck_speed_kph(edge: &EdgeCostInputs<'_>, options: &RouteCostingOptions) -> f64 {
    let class_cap = match edge.road_type {
        RoadType::Motorway => TRUCK_MAX_SPEED_KPH,
        RoadType::Primary => 80.0,
        RoadType::Secondary => 70.0,
        RoadType::Tertiary => 60.0,
        RoadType::Residential => 40.0,
        RoadType::Other => 30.0,
        RoadType::Track => 20.0,
        RoadType::Path => 10.0,
    };
    let mut speed = vehicle_base_speed_kph(edge, options)
        * wheeled_surface_speed_factor(edge.classes.surface, edge.has_ford())
        * wheeled_tracktype_speed_factor(edge.classes.tracktype);
    if let Some(hgv) = edge.profile_attrs.hgv_maxspeed_kph {
        speed = speed.min(f64::from(hgv));
    }
    if !edge.flags.has(EdgeCostFlags::FERRY) {
        speed = speed.min(class_cap);
    }
    speed.clamp(3.0, TRUCK_MAX_SPEED_KPH)
}

/// The truck's preference for a road class, on top of its time.
pub fn truck_cost_factor(edge: &EdgeCostInputs<'_>) -> f64 {
    let base = match edge.road_type {
        RoadType::Motorway | RoadType::Primary => 1.0,
        RoadType::Secondary => 1.1,
        RoadType::Tertiary => 1.25,
        RoadType::Residential => 1.6,
        RoadType::Other => 2.0,
        RoadType::Track => 10.0,
        RoadType::Path => 30.0,
    };
    if edge.profile_attrs.hgv_designated {
        base * 0.9
    } else {
        base
    }
}

/// Whether the truck of `options` may not use the edge: a dimension or
/// weight over the way's limit, or a load the way denies.
pub fn truck_exceeds_limits(attrs: &ProfileEdgeAttrs, options: &TruckOptions) -> bool {
    let over_cm = |limit: Option<u16>, value_m: f64| {
        limit.is_some_and(|limit| f64::from(limit) < value_m * 100.0)
    };
    let over_kg = |limit: Option<u32>, value_t: f64| {
        limit.is_some_and(|limit| f64::from(limit) < value_t * 1000.0)
    };
    over_cm(attrs.max_height_cm, options.height_m)
        || over_cm(attrs.max_width_cm, options.width_m)
        || over_cm(attrs.physical_width_cm, options.width_m)
        || over_cm(attrs.max_length_cm, options.length_m)
        || over_kg(attrs.max_weight_kg, options.weight_t)
        || over_kg(attrs.max_axle_load_kg, options.axle_load_t)
        || attrs.hazmat_denied & options.denied_by() != 0
}

/// The bicycle's travel time on an edge: at its flat speed, or by
/// [`crate::GradeSpeeds`] where the edge has elevation and is ridden (not a ferry,
/// steps or a dismount stretch).
pub(crate) fn bicycle_duration_s(
    edge: &EdgeCostInputs<'_>,
    options: &RouteCostingOptions,
    grades: &crate::GradeSpeeds,
) -> f64 {
    let speed = bicycle_speed_kph(edge, options);
    let ridden = !edge.flags.has(EdgeCostFlags::FERRY)
        && edge.classes.walkway != WalkwayCostClass::Steps
        && !edge.profile_attrs.bicycle_dismount;
    match edge.elevation {
        Some(elevation) if ridden => {
            grades.duration_s(f64::from(edge.distance_m), speed, &elevation)
        }
        _ => profile_duration_s(edge, speed),
    }
}

/// The truck's travel time on an edge: at its flat speed, or by
/// [`crate::GradeSpeeds`] where the edge has elevation (not on a ferry).
pub(crate) fn truck_duration_s(
    edge: &EdgeCostInputs<'_>,
    options: &RouteCostingOptions,
    grades: &crate::GradeSpeeds,
) -> f64 {
    let speed = truck_speed_kph(edge, options);
    match edge.elevation {
        Some(elevation) if !edge.flags.has(EdgeCostFlags::FERRY) => {
            grades.duration_s(f64::from(edge.distance_m), speed, &elevation)
        }
        _ => profile_duration_s(edge, speed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hazmat_loads_read_as_bits() {
        let options: TruckOptions =
            serde_json::from_str(r#"{"hazmat": ["flammable"], "adrTunnelCode": "D"}"#).unwrap();
        assert_eq!(options.hazmat, Hazmat::ALL | Hazmat::FLAMMABLE);
        assert_eq!(
            options.denied_by(),
            Hazmat::ALL | Hazmat::FLAMMABLE | Hazmat::ADR_D | Hazmat::ADR_E
        );
        let json = serde_json::to_value(options).unwrap();
        assert_eq!(json["hazmat"], serde_json::json!(["flammable"]));
        let none: TruckOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(none, TruckOptions::default());
        assert_eq!(none.denied_by(), 0);
    }

    #[test]
    fn trucks_stop_at_limits() {
        let options = TruckOptions::default();
        let attrs = ProfileEdgeAttrs {
            max_height_cm: Some(380),
            ..Default::default()
        };
        assert!(truck_exceeds_limits(&attrs, &options));
        let low = TruckOptions {
            height_m: 3.5,
            ..options
        };
        assert!(!truck_exceeds_limits(&attrs, &low));
        let weight = ProfileEdgeAttrs {
            max_weight_kg: Some(7_500),
            ..Default::default()
        };
        assert!(truck_exceeds_limits(&weight, &options));
        let hazmat = ProfileEdgeAttrs {
            hazmat_denied: Hazmat::WATER,
            ..Default::default()
        };
        assert!(!truck_exceeds_limits(&hazmat, &options));
        let water = TruckOptions {
            hazmat: Hazmat::ALL | Hazmat::WATER,
            ..options
        };
        assert!(truck_exceeds_limits(&hazmat, &water));
    }

    #[test]
    fn rough_surfaces_slow_road_bikes_most() {
        let gravel = EdgeCostClasses {
            surface: SurfaceCostClass::Gravel,
            ..Default::default()
        };
        let road = bicycle_surface_factor(BicycleType::Road, gravel, RoadType::Track);
        let mountain = bicycle_surface_factor(BicycleType::Mountain, gravel, RoadType::Track);
        assert!(road < mountain);
        assert_eq!(
            bicycle_surface_factor(
                BicycleType::Road,
                EdgeCostClasses::default(),
                RoadType::Residential
            ),
            1.0
        );
    }
}
