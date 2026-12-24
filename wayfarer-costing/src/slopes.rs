//! What the walking profiles cost with slopes, edge by edge, over a
//! package's sections: what the search arcs of their columns weigh in a
//! package with elevation ([`wayfarer_package::search_arcs`]).
//!
//! The stored walking costs are flat, and bounds made of them say nothing of
//! the hills: a walk across a range searches every way round it. The
//! compiler makes the arcs of these costs instead, and the engine reads them
//! as the bounds of slope-aware walks.

use std::sync::LazyLock;

use rayon::prelude::*;
use wayfarer_package::cch::{CchArcs, CustomizationArrays};
use wayfarer_package::format::{PackageFile, RoutingPackageError, Sections, road_type_from_rank};
use wayfarer_package::sar::{ACCESS_VEHICLE_PHYSICAL, ACCESS_WRONG_WAY};
use wayfarer_package::turn_cost::turn_floors;
use wayfarer_package::{MobilityProfile, ModeMask, RoadType, search_arcs};

use crate::turns::node_graph;
use crate::{
    CostModel, EdgeCostClasses, EdgeCostDecision, EdgeCostFlags, EdgeCostInputs, NoOverrides,
    ProfileEdgeAttrs, RouteCostingOptions,
};

/// The revision of what slopes do to the walking profiles' default costs.
/// Bump it with any change to them (a test pins their values): an engine
/// reads only arcs of its own revision, and builds the others when it needs
/// them. A change to the flat costs is `COSTING_MODEL_VERSION`'s.
pub const WALKING_SLOPE_REVISION: u32 = 1;

/// The profiles whose costs slopes change on foot.
pub const WALKING_PROFILES: [MobilityProfile; 2] =
    [MobilityProfile::OnFoot, MobilityProfile::Legged];

/// The SAR bits of an `EdgeProfileAccess` byte.
const SAR_ACCESS_BITS: u8 = ACCESS_VEHICLE_PHYSICAL | ACCESS_WRONG_WAY;

/// The costing inputs of `edge` from the attribute sections, as seen by the
/// profile of `profile_bit` and mode mask `profile_mask`, with its
/// `profile_attrs` (a bicycle's or truck's) and without its conditional tags
/// or elevation.
#[inline]
pub fn cost_inputs(
    g: &Sections<'_>,
    edge: u32,
    profile_bit: u16,
    profile_mask: ModeMask,
    profile_attrs: ProfileEdgeAttrs,
) -> EdgeCostInputs<'static> {
    let index = edge as usize;
    let shared = g.edge_shared_info[index] as usize;
    let tuple = g.cost_tuple(shared);
    let speed = |value: f32| (!value.is_nan()).then_some(value);
    let inferred = g.edge_inferred_speed(index);
    EdgeCostInputs {
        edge_id: g.edge_id(index),
        distance_m: g.edge_length[index],
        // Only `mask & profile_mask != 0` is ever tested, which the stored
        // access bit records exactly.
        mobility_mode_mask: if g.edge_access(index).profiles() & profile_bit != 0 {
            profile_mask
        } else {
            0
        },
        inferred_speed_kph: (inferred != 0).then(|| inferred - 1),
        road_type: road_type_from_rank(g.edge_road_rank(index)).unwrap_or(RoadType::Other),
        flags: EdgeCostFlags(g.si_cost_flags[tuple]),
        classes: EdgeCostClasses::unpack(g.si_cost_classes[tuple]),
        maxspeed_kph: speed(g.si_speeds[tuple * 3]),
        free_flow_speed_kph: speed(g.si_speeds[tuple * 3 + 1]),
        constrained_speed_kph: speed(g.si_speeds[tuple * 3 + 2]),
        conditional_restrictions: &[],
        sar_access: g.edge_access(index).sar() & SAR_ACCESS_BITS,
        legal_reason: g.legal_reason(shared).0,
        profile_attrs,
        elevation: None,
    }
}

/// What each edge of a package costs a walking profile under default
/// options, slopes included: the costs its requests are searched with, to
/// the bit, whatever the package stores.
#[derive(Clone, Copy)]
pub struct WalkingCosts<'g> {
    sections: &'g Sections<'g>,
    model: CostModel<'static>,
    profile_bit: u16,
    profile_mask: ModeMask,
}

impl<'g> WalkingCosts<'g> {
    pub fn new(sections: &'g Sections<'g>, profile: MobilityProfile) -> Self {
        static OPTIONS: LazyLock<RouteCostingOptions> = LazyLock::new(RouteCostingOptions::default);
        Self {
            sections,
            model: CostModel::new(profile, &OPTIONS),
            profile_bit: sections.profiles.bit(profile),
            profile_mask: profile.mobility_mode_mask(),
        }
    }

    /// The cost of `edge`; infinite where the profile may not walk.
    pub fn cost(&self, edge: u32) -> f32 {
        let (g, attrs) = (self.sections, ProfileEdgeAttrs::default());
        let inputs = cost_inputs(g, edge, self.profile_bit, self.profile_mask, attrs)
            .with_elevation(g.edge_elevation(edge as usize));
        match self.model.edge_cost_inputs(&inputs, &NoOverrides) {
            EdgeCostDecision::Allowed(costed) => costed.cost as f32,
            _ => f32::INFINITY,
        }
    }

    /// Every edge's cost.
    pub fn all(&self) -> Vec<f32> {
        (0..self.sections.edge_count as u32)
            .into_par_iter()
            .with_min_len(1 << 12)
            .map(|edge| self.cost(edge))
            .collect()
    }
}

/// Whether the search arcs `file` stores of slope-aware walking costs are
/// the ones its graph gives, bit for bit
/// ([`Sections::stored_slope_arcs`]); arcs of another
/// [`WALKING_SLOPE_REVISION`] are not checked (this build doesn't read
/// them).
pub fn check_stored(file: &PackageFile) -> Result<(), RoutingPackageError> {
    let g = file.view();
    let stored = WALKING_PROFILES
        .into_iter()
        .filter_map(|profile| {
            let column = g.profiles.column(profile)?;
            Some((
                profile,
                g.stored_slope_arcs(column, WALKING_SLOPE_REVISION)?,
            ))
        })
        .collect::<Vec<_>>();
    if stored.is_empty() {
        return Ok(());
    }
    let invalid = || {
        RoutingPackageError::Invalid(
            "the stored search arcs of walking costs with slopes are not the ones the package's \
             graph gives"
                .into(),
        )
    };
    let graph = node_graph(&g);
    let arcs = CchArcs::build(&graph, None).ok_or_else(invalid)?;
    let arrays = CustomizationArrays::build(&graph, &arcs).ok_or_else(invalid)?;
    let floors = turn_floors(&g);
    for (profile, stored) in stored {
        let costs = WalkingCosts::new(&g, profile).all();
        let given = search_arcs::build(&arcs, &arrays, &costs, &floors);
        if given.as_deref() != Some(stored.words()) {
            return Err(invalid());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use wayfarer_package::elevation::SegmentElevation;

    use super::*;
    use crate::{COSTING_MODEL_VERSION, WalkwayCostClass};

    /// Walking costs over every kind of slope, hashed: a change needs a new
    /// [`WALKING_SLOPE_REVISION`] (or [`COSTING_MODEL_VERSION`], when the
    /// flat costs change), or engines would bound walks with arcs that weigh
    /// the old ones.
    #[test]
    fn the_slope_costs_are_their_revisions() {
        let options = RouteCostingOptions::default();
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut climbs = Vec::new();
        for climb_dm in [0, 7, 40, 333, 1_500] {
            for descent_dm in [0, 25, 700] {
                for grades in [[0; 4], [3, 1, 5, 2], [9, 12, 11, 15], [15, 6, 15, 9]] {
                    let [rise, fall, max_up, max_down] = grades;
                    climbs.push(SegmentElevation {
                        climb_dm,
                        descent_dm,
                        rise,
                        fall,
                        max_up,
                        max_down,
                    });
                }
            }
        }
        for profile in WALKING_PROFILES {
            let model = CostModel::new(profile, &options);
            for walkway in [
                WalkwayCostClass::Other,
                WalkwayCostClass::Steps,
                WalkwayCostClass::Footpath,
                WalkwayCostClass::Track,
            ] {
                for (distance_m, elevation) in [12.5, 80.0, 900.0]
                    .into_iter()
                    .flat_map(|distance_m| climbs.iter().map(move |climb| (distance_m, *climb)))
                {
                    let inputs = EdgeCostInputs {
                        edge_id: 1,
                        distance_m,
                        mobility_mode_mask: profile.mobility_mode_mask(),
                        inferred_speed_kph: None,
                        road_type: RoadType::Path,
                        flags: EdgeCostFlags::default(),
                        classes: EdgeCostClasses {
                            walkway,
                            ..EdgeCostClasses::default()
                        },
                        maxspeed_kph: None,
                        free_flow_speed_kph: None,
                        constrained_speed_kph: None,
                        conditional_restrictions: &[],
                        sar_access: 0,
                        legal_reason: 0,
                        profile_attrs: ProfileEdgeAttrs::default(),
                        elevation: None,
                    }
                    .with_elevation(Some(elevation));
                    let EdgeCostDecision::Allowed(costed) =
                        model.edge_cost_inputs(&inputs, &NoOverrides)
                    else {
                        panic!("{profile:?} may walk a {walkway:?}");
                    };
                    for byte in (costed.cost as f32).to_bits().to_le_bytes() {
                        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
                    }
                }
            }
        }
        assert_eq!(
            (COSTING_MODEL_VERSION, WALKING_SLOPE_REVISION, hash),
            (1, 1, 12_230_439_901_038_752_940)
        );
    }
}
