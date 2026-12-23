//! Records: the road graph's edges and their costs, cached per search.

use std::cell::RefCell;
use std::rc::Rc;

use rustc_hash::FxHashMap;

use super::RECORD_CACHE_LIMIT;
use crate::costing::{CostingPolicy, EdgeCostDecision};
use crate::graph_access::GraphAccess;
use crate::graph_view::GraphViewEdge;
use crate::types::{MobilityProfile, RouteOptions};

/// A directed edge's search record and its request cost and duration (`None`
/// when the costing policy blocks it or the profile cannot use it).
pub(super) struct Edge {
    pub(super) record: GraphViewEdge,
    pub(super) costed: Option<(f64, f64)>,
}

impl Edge {
    pub(super) fn id(&self) -> u64 {
        self.record.edge.edge_id
    }

    pub(super) fn length(&self) -> f64 {
        f64::from(self.record.edge.distance_m)
    }

    pub(super) fn source(&self) -> usize {
        self.record.source_index as usize
    }

    pub(super) fn target(&self) -> usize {
        self.record.target_index as usize
    }

    pub(super) fn cost(&self) -> f64 {
        self.costed.map_or(f64::INFINITY, |(cost, _)| cost)
    }

    pub(super) fn duration(&self) -> f64 {
        self.costed.map_or(f64::INFINITY, |(_, duration)| duration)
    }
}

/// Road graph records, costed for one request, cached per query.
pub(super) struct Records<'a> {
    pub(super) access: &'a GraphAccess<'a>,
    profile: MobilityProfile,
    costing: CostingPolicy<'a>,
    /// On a strict pass: the relaxed policy, and the destination-only edges
    /// it costs because they lie in a pocket around the endpoints.
    pub(super) unblocked: Option<(CostingPolicy<'a>, rustc_hash::FxHashSet<u64>)>,
    /// The SAR `turn_restrictions` penalty per violated restriction (`None`:
    /// restrictions ban).
    restriction_penalty: Option<f64>,
    /// The request's transition costs (barriers, SAR R2 entry).
    transitions: crate::transitions::Transitions,
    edges: RefCell<FxHashMap<usize, Rc<Edge>>>,
    /// Every non-empty start of a required prefix of the profile's complex
    /// restrictions, read on first use.
    prefix_starts: std::cell::OnceCell<rustc_hash::FxHashSet<Vec<u64>>>,
    /// The profile's whole forbidden sequences by first edge, and every end
    /// of one (the whole sequence included), read on first use by searches
    /// that grow chains backwards.
    sequences: std::cell::OnceCell<Sequences>,
    /// The routing package's graph, for the two things the road graph cannot
    /// say: the order in-edges are listed in (`None`: road graph order) and
    /// the climb and grades sampled for an edge when the package was built.
    pub(super) package_order: Option<crate::package::SearchGraph<'a>>,
}

/// Whole forbidden sequences, for chains grown backwards.
#[derive(Default)]
struct Sequences {
    by_first: FxHashMap<u64, Vec<Vec<u64>>>,
    tails: rustc_hash::FxHashSet<Vec<u64>>,
}

impl<'a> Records<'a> {
    pub(super) fn new(
        access: &'a GraphAccess<'a>,
        profile: MobilityProfile,
        options: &'a RouteOptions,
        allow_destination_only: bool,
    ) -> Self {
        Self {
            access,
            profile,
            costing: CostingPolicy::with_destination_only_policy(
                profile,
                options,
                allow_destination_only,
            ),
            unblocked: None,
            restriction_penalty: crate::sar::restriction_penalty(options),
            transitions: crate::transitions::Transitions::of(
                options,
                profile,
                u16::from(wayfarer_package::format::format_2_profile_bit(profile)),
            ),
            edges: RefCell::default(),
            prefix_starts: std::cell::OnceCell::new(),
            sequences: std::cell::OnceCell::new(),
            package_order: None,
        }
    }

    fn sequences(&self) -> &Sequences {
        self.sequences.get_or_init(|| {
            let mut sequences = Sequences::default();
            for sequence in self.access.complex_restriction_sequences(self.profile) {
                for start in 0..sequence.len() {
                    sequences.tails.insert(sequence[start..].to_vec());
                }
                sequences
                    .by_first
                    .entry(sequence[0])
                    .or_default()
                    .push(sequence);
            }
            sequences
        })
    }

    /// The restriction context of a chain grown backwards (edge ids in
    /// path order) whose context was `next` and which then had `edge_id`
    /// prepended: the longest start of the chain that is an end of some
    /// forbidden sequence, the whole sequence included (empty if none), as
    /// the backward automaton keys labels. It fixes which edges may be
    /// prepended now and after any further prepending.
    pub(super) fn backward_context(&self, edge_id: u64, next: &[u64]) -> Vec<u64> {
        let tails = &self.sequences().tails;
        let mut chain = Vec::with_capacity(next.len() + 1);
        chain.push(edge_id);
        chain.extend_from_slice(next);
        (1..=chain.len())
            .rev()
            .map(|end| &chain[..end])
            .find(|start| tails.contains(*start))
            .map(<[u64]>::to_vec)
            .unwrap_or_default()
    }

    /// The restriction cost of prepending `previous` to a chain that starts
    /// with `next` (`chain`: its edge ids in path order, `next` first):
    /// `None` when a restriction bans it, else the SAR penalty for each
    /// restriction it completes (the simple one from `previous` to `next`,
    /// and each forbidden sequence the longer chain now starts with).
    pub(super) fn prepend_penalty(
        &self,
        previous: &Edge,
        next: &Edge,
        chain: impl FnOnce() -> Vec<u64>,
    ) -> Option<f64> {
        let simple = self.simple_restricted(previous, next);
        let starting = self.sequences().by_first.get(&previous.id());
        let complex = match starting {
            None => 0,
            Some(sequences) => {
                let chain = chain();
                sequences
                    .iter()
                    .filter(|sequence| chain.starts_with(&sequence[1..]))
                    .count()
            }
        };
        match self.restriction_penalty {
            None => (!simple && complex == 0).then_some(0.0),
            Some(penalty) => Some(penalty * (usize::from(simple) + complex) as f64),
        }
    }

    /// The edges into `node`, in the package's order when it is known (a
    /// search that expands them breaks equal-key ties as the package's does).
    pub(super) fn in_edges(&self, node: usize) -> Vec<usize> {
        let mut edges = self
            .access
            .incoming_raw_edge_indexes_to_raw_node_index(node)
            .map(<[usize]>::to_vec)
            .unwrap_or_default();
        if let Some(graph) = self.package_order {
            edges.sort_by_cached_key(|raw| {
                self.edge(*raw)
                    .and_then(|edge| graph.edge_for_id(edge.id()))
                    .unwrap_or(u32::MAX)
            });
        }
        edges
    }

    /// The restriction context of a path whose previous context was
    /// `previous` and which then traversed `edge_id`: the longest suffix that
    /// starts some complex restriction's required prefix (empty if none).
    pub(super) fn restriction_context(&self, previous: &[u64], edge_id: u64) -> Vec<u64> {
        let starts = self.prefix_starts.get_or_init(|| {
            let mut starts = rustc_hash::FxHashSet::default();
            for prefix in self.access.complex_restriction_prefixes(self.profile) {
                for end in 1..=prefix.len() {
                    starts.insert(prefix[..end].to_vec());
                }
            }
            starts
        });
        let mut path = previous.to_vec();
        path.push(edge_id);
        (0..path.len())
            .map(|start| &path[start..])
            .find(|suffix| starts.contains(*suffix))
            .map(<[u64]>::to_vec)
            .unwrap_or_default()
    }

    pub(super) fn edge(&self, raw: usize) -> Option<Rc<Edge>> {
        if let Some(edge) = self.edges.borrow().get(&raw) {
            return Some(edge.clone());
        }
        let mut record = self
            .access
            .edge_record_by_raw_edge_index(raw)?
            .to_view_edge();
        if let Some(graph) = self.package_order {
            record.elevation = graph
                .edge_for_id(record.edge.edge_id)
                .and_then(|edge| graph.edge_elevation(edge as usize));
        }
        let costing = match &self.unblocked {
            Some((relaxed, edges)) if edges.contains(&record.edge.edge_id) => relaxed,
            _ => &self.costing,
        };
        let costed = match costing.edge_cost(&record) {
            EdgeCostDecision::Allowed(costed) => Some((costed.cost, costed.duration_s)),
            EdgeCostDecision::Blocked | EdgeCostDecision::NotAccessible => None,
        };
        let edge = Rc::new(Edge { record, costed });
        let mut edges = self.edges.borrow_mut();
        if edges.len() >= RECORD_CACHE_LIMIT {
            edges.clear();
        }
        edges.insert(raw, edge.clone());
        Some(edge)
    }

    pub(super) fn edge_by_id(&self, edge_id: u64) -> Option<Rc<Edge>> {
        self.edge(self.access.raw_edge_index_for_edge_id(edge_id)?)
            .filter(|edge| edge.id() == edge_id)
    }

    pub(super) fn out_edges(&self, node: usize) -> Vec<usize> {
        self.access
            .outgoing_raw_edge_indexes_from_raw_node_index(node)
            .map(<[usize]>::to_vec)
            .unwrap_or_default()
    }

    pub(super) fn turn(&self, previous: &Edge, next: &Edge) -> f64 {
        let turn = self
            .costing
            .transition_cost_for_records(&previous.record, &next.record);
        turn + self.transition(previous, next)
    }

    /// The request's cost moving from `previous` onto `next` on the road
    /// graph's records: a SAR request's R2 entry into a wrong-way stretch,
    /// and the barrier at the node (see
    /// `crate::sar::barrier_applies`), costed as `crate::transitions` does.
    fn transition(&self, previous: &Edge, next: &Edge) -> f64 {
        use wayfarer_package::barrier::BarrierAccess;
        use wayfarer_package::sar::{ACCESS_WRONG_WAY, SarBarrierClass, edge_sar_bits};
        let mut cost = 0.0;
        if let Some(entry_s) = self.transitions.sar.and_then(|sar| sar.wrong_way_entry_s) {
            let wrong = |edge: &Edge| {
                edge_sar_bits(
                    &edge.record.shared_info,
                    edge.record.edge.traversal_direction,
                    edge.record.edge.mobility_mode_mask,
                ) & ACCESS_WRONG_WAY
                    != 0
            };
            if wrong(next) && !wrong(previous) {
                cost += entry_s;
            }
        }
        let barrier = &next.record.source;
        let barrier_cost = self.transitions.barrier_cost_of(
            SarBarrierClass::from_code(barrier.barrier_class),
            BarrierAccess::from_format_2(barrier.barrier_access),
        );
        // A U-turn on one segment does not pass the barrier.
        if barrier_cost == 0.0
            || previous.record.shared_info.shared_edge_info_id
                == next.record.shared_info.shared_edge_info_id
        {
            return cost;
        }
        let node = next.record.source_index as usize;
        let incident = self
            .access
            .outgoing_raw_edge_indexes_from_raw_node_index(node)
            .unwrap_or(&[])
            .iter()
            .chain(
                self.access
                    .incoming_raw_edge_indexes_to_raw_node_index(node)
                    .unwrap_or(&[]),
            )
            .filter_map(|raw| self.access.edge_record_by_raw_edge_index(*raw))
            .map(|record| {
                (
                    record.shared_info.shared_edge_info_id,
                    record.shared_info.osm_way_id,
                )
            })
            .collect::<Vec<_>>();
        let ends = |shared: u64, way: i64| {
            !incident
                .iter()
                .any(|(other, other_way)| *other != shared && way != 0 && *other_way == way)
        };
        let ends_edge = |edge: &Edge| {
            ends(
                edge.record.shared_info.shared_edge_info_id,
                edge.record.shared_info.osm_way_id,
            )
        };
        if ends_edge(previous)
            || ends_edge(next)
            || incident.iter().all(|(shared, way)| !ends(*shared, *way))
        {
            cost += barrier_cost;
        }
        cost
    }

    /// The junction delay added to durations wherever [`Self::turn`] is
    /// added to costs.
    pub(super) fn delay(&self, previous: &Edge, next: &Edge) -> f64 {
        self.costing
            .junction_delay_for_records(&previous.record, &next.record)
    }

    fn simple_restricted(&self, previous: &Edge, next: &Edge) -> bool {
        self.access.transition_restricted(
            previous.id(),
            next.id(),
            next.record.source.id,
            self.profile,
        )
    }

    /// The restriction cost of entering `next` from `previous` (`traversed`:
    /// else an untraversed seed, outside every simple restriction) after
    /// `path`: `None` when a restriction bans it, else the SAR penalty for
    /// each restriction it breaks (each simple one, and each distinct complex
    /// one whose required prefix `path` ends with).
    pub(super) fn restriction_penalty(
        &self,
        previous: &Edge,
        traversed: bool,
        path: impl FnOnce() -> Vec<u64>,
        next: &Edge,
    ) -> Option<f64> {
        let Some(penalty) = self.restriction_penalty else {
            let restricted = (traversed && self.simple_restricted(previous, next))
                || self.complex_restricted(path, next);
            return (!restricted).then_some(0.0);
        };
        let simple = traversed && self.simple_restricted(previous, next);
        let complex = if self
            .access
            .has_complex_restrictions_to_edge(next.id(), self.profile)
        {
            self.access
                .complex_restriction_count_for_path(&path(), next.id(), self.profile)
        } else {
            0
        };
        Some(penalty * (usize::from(simple) + complex) as f64)
    }

    /// Whether `path` (traversed edge ids, oldest first) ends with a complex
    /// restriction's required prefix towards `next`.
    fn complex_restricted(&self, path: impl FnOnce() -> Vec<u64>, next: &Edge) -> bool {
        self.access
            .has_complex_restrictions_to_edge(next.id(), self.profile)
            && self
                .access
                .complex_transition_restricted_for_path(&path(), next.id(), self.profile)
    }
}
