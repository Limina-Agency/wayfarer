//! Costs a request adds at transitions between edges, outside the bounds'
//! metric like turn costs (they only raise costs, so the bounds hold):
//! barriers and a SAR request's
//! entry into a wrong-way stretch (R2). A SAR request's `barriers`
//! relaxation (R4) replaces a barrier's normal effect on vehicles with its
//! own costs.

pub use wayfarer_costing::turns::{GATE_ON_FOOT_S, GATE_VEHICLE_S};
use wayfarer_costing::turns::{barrier_access_cost, barrier_applies, barrier_cost, gate_s};
use wayfarer_package::barrier::BarrierAccess;
use wayfarer_package::format::{EDGE_FLAG_BARRIER_AT_TARGET, Sections};
use wayfarer_package::sar::SarBarrierClass;

use crate::sar::SarTransitions;
use crate::types::MobilityProfile;

/// A request's transition costs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Transitions {
    profile_bit: u16,
    gate_s: f64,
    /// A SAR request's transition costs (R2 entry, R4 barriers).
    pub(crate) sar: Option<SarTransitions>,
}

impl Transitions {
    /// The transitions of a request for `profile`, whose bit in the graph's
    /// barrier access is `profile_bit`.
    pub(crate) fn of(
        options: &crate::types::RouteOptions,
        profile: MobilityProfile,
        profile_bit: u16,
    ) -> Self {
        Self {
            profile_bit,
            gate_s: gate_s(profile),
            sar: SarTransitions::of(options, profile),
        }
    }

    /// These transitions without a SAR request's (whose barrier costs can be
    /// below a normal barrier's effect): what every request of the profile
    /// adds to turn costs.
    pub(crate) fn without_sar(self) -> Self {
        Self { sar: None, ..self }
    }

    /// What the profile loses at a gate.
    pub(crate) fn gate_s(&self) -> f64 {
        self.gate_s
    }

    /// Whether leaving an edge with these `EDGE_FLAG_*` bits costs nothing
    /// more ([`Self::cost`] is 0 onto every edge).
    #[inline]
    pub(crate) fn free_after(&self, flags: u8) -> bool {
        self.sar.is_none() && flags & EDGE_FLAG_BARRIER_AT_TARGET == 0
    }

    /// The cost added moving from compact edge `previous` onto `next`
    /// (infinite: a barrier closes the transition).
    #[inline]
    pub(crate) fn cost(&self, g: &Sections<'_>, previous: u32, next: u32) -> f64 {
        let Some(sar) = &self.sar else {
            return barrier_cost(g, previous, next, self.profile_bit, self.gate_s);
        };
        let mut cost = sar.entry_cost(g, previous, next);
        if g.edge_flags(previous as usize) & EDGE_FLAG_BARRIER_AT_TARGET != 0 {
            cost += self.sar_barrier_cost(g, previous, next);
        }
        cost
    }

    /// The cost of the barrier at the node between `previous` and `next`,
    /// when the transition passes it, to a SAR request.
    fn sar_barrier_cost(&self, g: &Sections<'_>, previous: u32, next: u32) -> f64 {
        let node = g.edge_target(previous as usize);
        let Some((class, access)) = g.barrier_at(node) else {
            return 0.0;
        };
        let cost = self.barrier_cost_of(class, access);
        if cost == 0.0 || !barrier_applies(g, node, previous, next) {
            return 0.0;
        }
        cost
    }

    /// What passing a barrier of SAR `class` and normal `access` costs this
    /// request: R4's cost for a vehicle class when the request enables it,
    /// else the barrier's effect on the profile.
    pub(crate) fn barrier_cost_of(
        &self,
        class: Option<SarBarrierClass>,
        access: BarrierAccess,
    ) -> f64 {
        if let (Some(sar), Some(class)) = (self.sar.filter(|sar| sar.barriers.is_some()), class) {
            return sar.barrier_cost(class);
        }
        barrier_access_cost(access, self.profile_bit, self.gate_s)
    }
}
