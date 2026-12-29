//! Destination-only roads: private, customer, destination, permit and
//! delivery roads a vehicle may use to reach somewhere on them, never to pass
//! through (the roads Valhalla marks `destination_only`).
//!
//! A strict search runs on a column that blocks every destination-only edge,
//! and unblocks only the *pockets* around its endpoints: the connected sets of
//! destination-only edges the profile may use that an origin or destination
//! candidate lies on. So a path starts or ends inside a pocket and crosses no
//! other. An endpoint that cannot leave without crossing one (a square ringed
//! by private streets) finds no path, and the search retries on the relaxed
//! column.
//!
//! Unblocking goes through the request's sparse cost overrides, so the search
//! loops know nothing of it: the potentials take the unblocked edges as
//! discount gates (`search::gates`), and the walks stay exact, the strict
//! column with a pocket unblocked using no edge the stored column (which
//! classified the pieces) cannot.

use std::sync::{Arc, Mutex};

use rustc_hash::{FxHashMap, FxHashSet};

use wayfarer_costing::{EdgeCostDecision, EdgeCostFlags};

use super::{RoutingPackage, SearchGraph, profile_slot};
use crate::costing::CostingPolicy;
use crate::types::{MobilityProfile, RouteOptions};

/// The destination-only edges a profile may use, grouped into pockets as
/// requests reach them. A pocket is found by a walk from one of its edges
/// over the destination-only edges at its nodes, both ways, and is named
/// by its least edge; the walks are kept, so each pocket is walked once.
/// Nothing here scans every edge or node.
#[derive(Debug)]
pub(crate) struct DestinationPockets {
    /// The profile's bit in the package's access masks.
    bit: u16,
    /// Whether any costing tuple is destination-only. When none is, no edge
    /// is, and the strict column is the relaxed one.
    any: bool,
    walked: Mutex<Walked>,
}

#[derive(Debug, Default)]
struct Walked {
    /// Each walked edge's pocket.
    pocket_of: FxHashMap<u32, u32>,
    /// Each walked pocket's edges, ascending.
    edges: FxHashMap<u32, Arc<[u32]>>,
}

impl DestinationPockets {
    pub(crate) fn new(graph: SearchGraph<'_>, profile: MobilityProfile) -> Self {
        Self {
            bit: graph.profile_bit(profile),
            any: graph
                .si_cost_flags
                .iter()
                .any(|flags| EdgeCostFlags(*flags).has(EdgeCostFlags::DESTINATION_ONLY)),
            walked: Mutex::default(),
        }
    }

    /// Whether the package may have destination-only edges: false when no
    /// costing tuple is destination-only. (A package whose destination-only
    /// tuples are only on edges the profile can't use runs its strict pass
    /// on a column that blocks nothing more than the relaxed one, and finds
    /// the same paths.)
    pub(crate) fn is_empty(&self) -> bool {
        !self.any
    }

    /// Bytes held by the walked pockets (estimated: map entries and edge
    /// lists).
    pub(crate) fn heap_bytes(&self) -> usize {
        let walked = self
            .walked
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        walked.pocket_of.capacity() * 9
            + walked.edges.capacity() * 25
            + walked
                .edges
                .values()
                .map(|edges| edges.len() * 4)
                .sum::<usize>()
    }

    /// Forgets the walked pockets; requests walk them again.
    pub(crate) fn forget(&self) {
        *self
            .walked
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Walked::default();
    }

    /// Whether `edge` is destination-only and the profile may use it.
    fn holds(&self, graph: &SearchGraph<'_>, edge: u32) -> bool {
        let index = edge as usize;
        graph.edge_access(index).profiles() & self.bit != 0 && {
            let tuple = graph.cost_tuple(graph.edge_shared_info[index] as usize);
            EdgeCostFlags(graph.si_cost_flags[tuple]).has(EdgeCostFlags::DESTINATION_ONLY)
        }
    }

    /// The pocket `edge` lies in, if any: the least edge of the pocket.
    pub(crate) fn pocket_of(&self, graph: &SearchGraph<'_>, edge: u32) -> Option<u32> {
        if !self.any || !self.holds(graph, edge) {
            return None;
        }
        let mut walked = self
            .walked
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(pocket) = walked.pocket_of.get(&edge) {
            return Some(*pocket);
        }
        let edges = self.walk(graph, edge);
        let pocket = edges[0];
        for member in &edges {
            walked.pocket_of.insert(*member, pocket);
        }
        walked.edges.insert(pocket, edges.into());
        Some(pocket)
    }

    /// The edges of `pocket`, ascending; empty for a pocket
    /// [`Self::pocket_of`] hasn't named.
    pub(crate) fn pocket_edges(&self, pocket: u32) -> Arc<[u32]> {
        let walked = self
            .walked
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        walked.edges.get(&pocket).cloned().unwrap_or_default()
    }

    /// The destination-only edges the profile may use that are connected
    /// to `edge` (one of them) through their nodes, ascending: those
    /// leaving the nodes reached from `edge`'s ends over such edges, in
    /// either direction.
    fn walk(&self, graph: &SearchGraph<'_>, edge: u32) -> Vec<u32> {
        let mut seen = FxHashSet::default();
        let mut stack = vec![
            graph.edge_source(edge as usize),
            graph.edge_target(edge as usize),
        ];
        let mut edges = Vec::new();
        while let Some(node) = stack.pop() {
            if !seen.insert(node) {
                continue;
            }
            let node = node as usize;
            for out in graph.first_out[node]..graph.first_out[node + 1] {
                if self.holds(graph, out) {
                    edges.push(out);
                    stack.push(graph.edge_target(out as usize));
                }
            }
            for (into, source) in graph.in_edges(node) {
                if self.holds(graph, into) {
                    stack.push(source);
                }
            }
        }
        edges.sort_unstable();
        edges
    }
}

/// Whether a request runs its strict pass first: the vehicles destination-only
/// roads confine (emergency vehicles have business on them, walkers are not
/// through traffic, and a SAR request whose R1 names `private` or
/// `customers` may cross them, see `sar::lifts_destination_only`), and any
/// profile with `avoid_destination_only >= 1`.
#[allow(deprecated)]
pub(crate) fn strict_destination_only(options: &RouteOptions, profile: MobilityProfile) -> bool {
    let confined = matches!(
        profile,
        MobilityProfile::Default | MobilityProfile::Wheeled | MobilityProfile::Tracked
    ) && !crate::sar::lifts_destination_only(options, profile);
    confined
        || (options.costing.avoid_destination_only.is_finite()
            && options.costing.avoid_destination_only >= 1.0)
}

impl RoutingPackage {
    /// The pockets of `profile`, grouped on first use.
    pub(crate) fn destination_pockets(&self, profile: MobilityProfile) -> &DestinationPockets {
        self.destination_pockets[profile_slot(profile)]
            .get_or_init(|| DestinationPockets::new(self.view(), profile))
    }

    /// [`strict_destination_only`] where the package has anything to confine:
    /// without destination-only edges the strict column is the relaxed one.
    pub(crate) fn confines_destination_only(
        &self,
        options: &RouteOptions,
        profile: MobilityProfile,
    ) -> bool {
        strict_destination_only(options, profile) && !self.destination_pockets(profile).is_empty()
    }

    /// Unblocks, for a search on the strict column, the pockets around
    /// `endpoints` (candidate edges of its origins and destinations): each of
    /// their edges is costed by the relaxed policy, in `cost_overrides` and
    /// (the strict column has no duration for it) `durations`. Returns those
    /// costs, which an overlay's split edges among them take as their
    /// fragments' (see [`relax_split_costs`]).
    pub(crate) fn unblock_destination_pockets(
        &self,
        options: &RouteOptions,
        profile: MobilityProfile,
        endpoints: impl IntoIterator<Item = u32>,
        cost_overrides: &mut FxHashMap<u32, f32>,
        durations: &mut FxHashMap<u32, f32>,
    ) -> FxHashMap<u32, f32> {
        let mut unblocked = FxHashMap::default();
        let graph = self.view();
        let pockets = self.destination_pockets(profile);
        let relaxed = CostingPolicy::new(profile, options);
        let (bit, mask) = (graph.profile_bit(profile), profile.mobility_mode_mask());
        let mut seen = FxHashSet::default();
        for endpoint in endpoints {
            let Some(pocket) = pockets.pocket_of(&graph, endpoint) else {
                continue;
            };
            if !seen.insert(pocket) {
                continue;
            }
            for edge in pockets.pocket_edges(pocket).iter() {
                if let EdgeCostDecision::Allowed(costed) =
                    graph.edge_cost_decision(&relaxed, *edge, bit, mask)
                {
                    cost_overrides.insert(*edge, costed.cost as f32);
                    durations.insert(*edge, costed.duration_s as f32);
                    unblocked.insert(*edge, costed.cost as f32);
                }
            }
        }
        unblocked
    }
}

/// Costs an overlay's split edges that lie in an unblocked pocket
/// (`unblocked`, from `unblock_destination_pockets`) as the pocket's other
/// edges: `split_cost` came from the strict policy, which refuses them.
pub(crate) fn relax_split_costs(
    unblocked: &FxHashMap<u32, f32>,
    split_cost: &mut FxHashMap<u32, f32>,
) {
    for (edge, cost) in split_cost.iter_mut() {
        if let Some(relaxed) = unblocked.get(edge) {
            *cost = *relaxed;
        }
    }
}
