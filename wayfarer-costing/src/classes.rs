//! Build-time classes of free-form OSM tags (surface, tracktype, smoothness,
//! trail grades, sidewalks, crossings) and the per-edge cost inputs they feed.

use serde::{Deserialize, Serialize};
use wayfarer_package::sar::{
    SarEdgeFacts, SarPathClass, SarWidthClass, cost_classes as sar_cost_classes,
};
use wayfarer_package::{GraphViewEdge, RoadEdge, RoadType, SharedEdgeInfo};

/// Build-time cost classification of the free-form OSM `surface` tag.
///
/// Every costing function that reads `surface` partitions the tag values into
/// exactly these groups, so the class — computed once by the tile writer with
/// [`surface_cost_class`] — yields bit-identical factors to matching on the
/// original string at query time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SurfaceCostClass {
    #[default]
    Other,
    Paved,
    Gravel,
    Dirt,
    Mud,
    Sand,
    Cobblestone,
}

pub fn surface_cost_class(surface: Option<&str>) -> SurfaceCostClass {
    match surface {
        Some("asphalt" | "paved" | "concrete" | "concrete:plates" | "concrete:lanes") => {
            SurfaceCostClass::Paved
        }
        Some("gravel" | "compacted" | "fine_gravel") => SurfaceCostClass::Gravel,
        Some("dirt" | "earth" | "ground") => SurfaceCostClass::Dirt,
        Some("mud") => SurfaceCostClass::Mud,
        Some("sand") => SurfaceCostClass::Sand,
        Some("cobblestone" | "sett" | "paving_stones") => SurfaceCostClass::Cobblestone,
        _ => SurfaceCostClass::Other,
    }
}

/// Build-time cost classification of the OSM `tracktype` tag (see
/// [`SurfaceCostClass`] for the parity argument).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TracktypeCostClass {
    #[default]
    Other,
    Grade1,
    Grade2,
    Grade3,
    Grade4,
    Grade5,
}

pub fn tracktype_cost_class(tracktype: Option<&str>) -> TracktypeCostClass {
    match tracktype {
        Some("grade1") => TracktypeCostClass::Grade1,
        Some("grade2") => TracktypeCostClass::Grade2,
        Some("grade3") => TracktypeCostClass::Grade3,
        Some("grade4") => TracktypeCostClass::Grade4,
        Some("grade5") => TracktypeCostClass::Grade5,
        _ => TracktypeCostClass::Other,
    }
}

/// Build-time cost classification of the OSM `smoothness` tag (see
/// [`SurfaceCostClass`] for the parity argument).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SmoothnessCostClass {
    #[default]
    Other,
    Good,
    Intermediate,
    Bad,
    VeryBad,
    Horrible,
}

pub fn smoothness_cost_class(smoothness: Option<&str>) -> SmoothnessCostClass {
    match smoothness {
        Some("excellent" | "good") => SmoothnessCostClass::Good,
        Some("intermediate") => SmoothnessCostClass::Intermediate,
        Some("bad") => SmoothnessCostClass::Bad,
        Some("very_bad") => SmoothnessCostClass::VeryBad,
        Some("horrible" | "very_horrible" | "impassable") => SmoothnessCostClass::Horrible,
        _ => SmoothnessCostClass::Other,
    }
}

/// Build-time cost classification of the OSM `highway` tag as read by the
/// pedestrian speed models (see [`SurfaceCostClass`] for the parity argument).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WalkwayCostClass {
    #[default]
    Other,
    Steps,
    Footpath,
    Track,
}

pub fn walkway_cost_class(highway: Option<&str>) -> WalkwayCostClass {
    match highway {
        Some("steps") => WalkwayCostClass::Steps,
        Some("footway" | "path" | "pedestrian" | "bridleway" | "cycleway") => {
            WalkwayCostClass::Footpath
        }
        Some("track") => WalkwayCostClass::Track,
        _ => WalkwayCostClass::Other,
    }
}

/// Build-time cost classification of the OSM `sac_scale` hiking-difficulty tag
/// (see [`SurfaceCostClass`] for the parity argument).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SacScaleClass {
    #[default]
    Other,
    Hiking,
    MountainHiking,
    DemandingMountainHiking,
    AlpineHiking,
    DemandingAlpineHiking,
    DifficultAlpineHiking,
}

pub fn sac_scale_class(sac_scale: Option<&str>) -> SacScaleClass {
    match sac_scale {
        Some("hiking") => SacScaleClass::Hiking,
        Some("mountain_hiking") => SacScaleClass::MountainHiking,
        Some("demanding_mountain_hiking") => SacScaleClass::DemandingMountainHiking,
        Some("alpine_hiking") => SacScaleClass::AlpineHiking,
        Some("demanding_alpine_hiking") => SacScaleClass::DemandingAlpineHiking,
        Some("difficult_alpine_hiking") => SacScaleClass::DifficultAlpineHiking,
        _ => SacScaleClass::Other,
    }
}

/// Build-time cost classification of the OSM `mtb:scale` tag. Values are
/// `0`..`6`; anything else is `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MtbScaleClass {
    #[default]
    Other,
    Scale0,
    Scale1,
    Scale2,
    Scale3,
    Scale4,
    Scale5,
    Scale6,
}

pub fn mtb_scale_class(mtb_scale: Option<&str>) -> MtbScaleClass {
    // `mtb:scale` is sometimes tagged with a `+`/`-` qualifier (`3+`); the base
    // grade is what costing needs, so read the leading digit.
    match mtb_scale.map(|value| value.trim()).and_then(|value| {
        value
            .chars()
            .next()
            .filter(|character| character.is_ascii_digit())
    }) {
        Some('0') => MtbScaleClass::Scale0,
        Some('1') => MtbScaleClass::Scale1,
        Some('2') => MtbScaleClass::Scale2,
        Some('3') => MtbScaleClass::Scale3,
        Some('4') => MtbScaleClass::Scale4,
        Some('5') => MtbScaleClass::Scale5,
        Some('6') => MtbScaleClass::Scale6,
        _ => MtbScaleClass::Other,
    }
}

/// Build-time cost classification of the OSM `trail_visibility` tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TrailVisibilityClass {
    #[default]
    Other,
    Excellent,
    Good,
    Intermediate,
    Bad,
    Horrible,
    NoVisibility,
}

pub fn trail_visibility_class(trail_visibility: Option<&str>) -> TrailVisibilityClass {
    match trail_visibility {
        Some("excellent") => TrailVisibilityClass::Excellent,
        Some("good") => TrailVisibilityClass::Good,
        Some("intermediate") => TrailVisibilityClass::Intermediate,
        Some("bad") => TrailVisibilityClass::Bad,
        Some("horrible") => TrailVisibilityClass::Horrible,
        Some("no") => TrailVisibilityClass::NoVisibility,
        _ => TrailVisibilityClass::Other,
    }
}

/// Build-time cost classification of the OSM `sidewalk` tag — which side of a
/// carriageway carries a walkway, for pedestrian costing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SidewalkClass {
    #[default]
    Other,
    None,
    Left,
    Right,
    Both,
    Separate,
}

pub fn sidewalk_class(sidewalk: Option<&str>) -> SidewalkClass {
    match sidewalk {
        Some("no" | "none") => SidewalkClass::None,
        Some("left") => SidewalkClass::Left,
        Some("right") => SidewalkClass::Right,
        Some("both" | "yes") => SidewalkClass::Both,
        Some("separate") => SidewalkClass::Separate,
        _ => SidewalkClass::Other,
    }
}

/// Build-time cost classification of the OSM `crossing` tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CrossingClass {
    #[default]
    Other,
    TrafficSignals,
    Marked,
    Unmarked,
    Informal,
}

pub fn crossing_class(crossing: Option<&str>) -> CrossingClass {
    match crossing {
        Some("traffic_signals") => CrossingClass::TrafficSignals,
        Some("marked" | "zebra" | "uncontrolled") => CrossingClass::Marked,
        Some("unmarked") => CrossingClass::Unmarked,
        Some("informal" | "no") => CrossingClass::Informal,
        _ => CrossingClass::Other,
    }
}

/// All string-derived cost inputs an edge needs during search, precomputed at
/// tile-build time so the search payload does not need to ship the attribution
/// strings themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct EdgeCostClasses {
    pub surface: SurfaceCostClass,
    pub tracktype: TracktypeCostClass,
    pub smoothness: SmoothnessCostClass,
    pub walkway: WalkwayCostClass,
    /// `!route_refs.is_empty()` on the original shared info (note: counts raw
    /// entries, matching the historical `route_ref_factor` gate exactly).
    pub has_route_refs: bool,
    pub sac_scale: SacScaleClass,
    pub mtb_scale: MtbScaleClass,
    pub trail_visibility: TrailVisibilityClass,
    pub sidewalk: SidewalkClass,
    pub crossing: CrossingClass,
    /// The path class R5 `vehicle_on_paths` opens (none outside the
    /// `footpath` walkway class). Not a cost input: packed with `walkway`.
    #[serde(default)]
    pub path_class: SarPathClass,
    /// The way's width class (`width`, else `est_width`), for R5's width
    /// filter. Not a cost input.
    #[serde(default)]
    pub width: SarWidthClass,
}

impl EdgeCostClasses {
    pub fn from_shared_info(info: &SharedEdgeInfo) -> Self {
        Self {
            surface: surface_cost_class(info.surface.as_deref()),
            tracktype: tracktype_cost_class(info.tracktype.as_deref()),
            smoothness: smoothness_cost_class(info.smoothness.as_deref()),
            walkway: walkway_cost_class(info.highway.as_deref()),
            has_route_refs: !info.route_refs.is_empty(),
            sac_scale: sac_scale_class(info.sac_scale.as_deref()),
            mtb_scale: mtb_scale_class(info.mtb_scale.as_deref()),
            trail_visibility: trail_visibility_class(info.trail_visibility.as_deref()),
            sidewalk: sidewalk_class(info.sidewalk.as_deref()),
            crossing: crossing_class(info.crossing.as_deref()),
            path_class: SarPathClass::from_highway(info.highway.as_deref()),
            width: SarWidthClass::from_width_cm(info.physical_width_cm),
        }
    }
}

impl EdgeCostClasses {
    /// Packs every class into one word (3 bits per enum, bit 31 for
    /// `has_route_refs`), for the routing package's per-shared-info section.
    /// The walkway field (bits 9–11) also carries the path class, and bits
    /// 27–29 the width class (`wayfarer_package::sar::cost_classes`).
    pub fn pack(&self) -> u32 {
        let walkway = match self.walkway {
            WalkwayCostClass::Footpath => sar_cost_classes::path_code(self.path_class)
                .unwrap_or(sar_cost_classes::FOOTPATH_CODE),
            other => other as u32,
        };
        (self.surface as u32)
            | (self.tracktype as u32) << 3
            | (self.smoothness as u32) << 6
            | walkway << sar_cost_classes::WALKWAY_SHIFT
            | (self.sac_scale as u32) << 12
            | (self.mtb_scale as u32) << 15
            | (self.trail_visibility as u32) << 18
            | (self.sidewalk as u32) << 21
            | (self.crossing as u32) << 24
            | sar_cost_classes::width_bits(self.width)
            | u32::from(self.has_route_refs) << 31
    }

    /// Inverse of [`Self::pack`]; out-of-range fields read as `Other`.
    pub fn unpack(word: u32) -> Self {
        use CrossingClass as C;
        use MtbScaleClass as M;
        use SacScaleClass as A;
        use SidewalkClass as W;
        use SmoothnessCostClass as S;
        use SurfaceCostClass as F;
        use TracktypeCostClass as T;
        use TrailVisibilityClass as V;
        use WalkwayCostClass as K;
        fn pick<T: Copy + Default>(values: &[T], index: u32) -> T {
            values.get(index as usize).copied().unwrap_or_default()
        }
        let field = |shift: u32| (word >> shift) & 0b111;
        Self {
            surface: pick(
                &[
                    F::Other,
                    F::Paved,
                    F::Gravel,
                    F::Dirt,
                    F::Mud,
                    F::Sand,
                    F::Cobblestone,
                ],
                field(0),
            ),
            tracktype: pick(
                &[
                    T::Other,
                    T::Grade1,
                    T::Grade2,
                    T::Grade3,
                    T::Grade4,
                    T::Grade5,
                ],
                field(3),
            ),
            smoothness: pick(
                &[
                    S::Other,
                    S::Good,
                    S::Intermediate,
                    S::Bad,
                    S::VeryBad,
                    S::Horrible,
                ],
                field(6),
            ),
            walkway: if sar_cost_classes::is_footpath_code(field(9)) {
                K::Footpath
            } else {
                pick(&[K::Other, K::Steps, K::Footpath, K::Track], field(9))
            },
            sac_scale: pick(
                &[
                    A::Other,
                    A::Hiking,
                    A::MountainHiking,
                    A::DemandingMountainHiking,
                    A::AlpineHiking,
                    A::DemandingAlpineHiking,
                    A::DifficultAlpineHiking,
                ],
                field(12),
            ),
            mtb_scale: pick(
                &[
                    M::Other,
                    M::Scale0,
                    M::Scale1,
                    M::Scale2,
                    M::Scale3,
                    M::Scale4,
                    M::Scale5,
                    M::Scale6,
                ],
                field(15),
            ),
            trail_visibility: pick(
                &[
                    V::Other,
                    V::Excellent,
                    V::Good,
                    V::Intermediate,
                    V::Bad,
                    V::Horrible,
                    V::NoVisibility,
                ],
                field(18),
            ),
            sidewalk: pick(
                &[W::Other, W::None, W::Left, W::Right, W::Both, W::Separate],
                field(21),
            ),
            crossing: pick(
                &[
                    C::Other,
                    C::TrafficSignals,
                    C::Marked,
                    C::Unmarked,
                    C::Informal,
                ],
                field(24),
            ),
            has_route_refs: word >> 31 != 0,
            path_class: sar_cost_classes::path_class(word),
            width: sar_cost_classes::width_class(word),
        }
    }
}

/// Boolean shared-info attributes that costing reads, packed into one byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EdgeCostFlags(pub u8);

impl EdgeCostFlags {
    pub const TOLL: u8 = 1 << 0;
    pub const FERRY: u8 = 1 << 1;
    pub const GATE: u8 = 1 << 2;
    pub const ACCESS_RESTRICTED: u8 = 1 << 3;
    pub const DESTINATION_ONLY: u8 = 1 << 4;
    pub const FORD: u8 = 1 << 5;
    pub const TUNNEL: u8 = 1 << 6;

    pub fn from_shared_info(info: &SharedEdgeInfo) -> Self {
        let bit = |set: bool, bit: u8| if set { bit } else { 0 };
        Self(
            bit(info.is_toll, Self::TOLL)
                | bit(info.is_ferry, Self::FERRY)
                | bit(info.has_gate, Self::GATE)
                | bit(info.is_access_restricted, Self::ACCESS_RESTRICTED)
                | bit(info.is_destination_only, Self::DESTINATION_ONLY)
                | bit(info.has_ford, Self::FORD)
                | bit(info.is_tunnel, Self::TUNNEL),
        )
    }

    #[inline]
    pub fn has(self, bit: u8) -> bool {
        self.0 & bit != 0
    }
}

/// Everything the edge costing function reads about one directed edge. A
/// materialized record gives it ([`EdgeCostInputs::from_record`]: the
/// package build, per-edge overrides and the reference oracle); the package's
/// attribute sections give it for derived columns. Both cost it with
/// [`CostModel::edge_cost_inputs`](crate::CostModel::edge_cost_inputs), so
/// derived columns equal record costs by construction.
#[derive(Debug, Clone, Copy)]
pub struct EdgeCostInputs<'a> {
    pub edge_id: u64,
    pub distance_m: f32,
    pub mobility_mode_mask: wayfarer_package::ModeMask,
    pub inferred_speed_kph: Option<u16>,
    pub road_type: RoadType,
    pub flags: EdgeCostFlags,
    pub classes: EdgeCostClasses,
    pub maxspeed_kph: Option<f32>,
    pub free_flow_speed_kph: Option<f32>,
    pub constrained_speed_kph: Option<f32>,
    /// Raw `*:conditional` strings; only read when the options carry an
    /// evaluation time.
    pub conditional_restrictions: &'a [String],
    /// The edge's SAR bits (`wayfarer_package::sar::ACCESS_*`) and
    /// its way's legal reason byte: what a SAR request's relaxations need to
    /// open an edge its profile may not legally use.
    pub sar_access: u8,
    pub legal_reason: u8,
    /// What the bicycle and truck profiles read beyond the classes, in the
    /// edge's direction of travel.
    pub profile_attrs: crate::ProfileEdgeAttrs,
    /// The edge's elevation in its direction of travel, when the package
    /// stores it and the edge is on the terrain; the bicycle, the truck and
    /// the walking profiles read it.
    pub elevation: Option<wayfarer_package::elevation::SegmentElevation>,
}

impl<'a> EdgeCostInputs<'a> {
    pub fn from_parts(edge: &RoadEdge, info: &'a SharedEdgeInfo, classes: EdgeCostClasses) -> Self {
        Self {
            edge_id: edge.edge_id,
            distance_m: edge.distance_m,
            mobility_mode_mask: edge.mobility_mode_mask,
            inferred_speed_kph: edge.inferred_speed_kph,
            road_type: info.road_type,
            flags: EdgeCostFlags::from_shared_info(info),
            classes,
            maxspeed_kph: info.maxspeed_kph,
            free_flow_speed_kph: info.free_flow_speed_kph,
            constrained_speed_kph: info.constrained_speed_kph,
            conditional_restrictions: &info.conditional_restrictions,
            sar_access: wayfarer_package::sar::edge_sar_bits(
                info,
                edge.traversal_direction,
                edge.mobility_mode_mask,
            ),
            legal_reason: info.legal_reason,
            profile_attrs: crate::ProfileEdgeAttrs::from_shared_info(
                info,
                edge.traversal_direction,
            ),
            elevation: None,
        }
    }

    pub fn from_record(record: &'a GraphViewEdge) -> Self {
        Self::from_parts(
            &record.edge,
            &record.shared_info,
            EdgeCostClasses::from_shared_info(&record.shared_info),
        )
        .with_elevation(record.elevation)
    }

    /// These inputs with the edge's elevation (in its direction of travel);
    /// an unknown record reads as none.
    pub fn with_elevation(
        mut self,
        elevation: Option<wayfarer_package::elevation::SegmentElevation>,
    ) -> Self {
        self.elevation = elevation.filter(|record| record.is_known());
        self
    }

    #[inline]
    pub(crate) fn has_ford(&self) -> bool {
        self.flags.has(EdgeCostFlags::FORD)
    }

    /// What the SAR relaxations read about the edge.
    pub fn sar_facts(&self) -> SarEdgeFacts {
        SarEdgeFacts {
            access: self.sar_access,
            reason: wayfarer_package::sar::LegalReason(self.legal_reason),
            path: self.classes.path_class,
            width: self.classes.width,
        }
    }
}
