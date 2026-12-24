//! Edge-based (turn-expanded) CCH potentials: lower bounds that count turn
//! costs and turn restrictions, for the edge-based searches of
//! `package::search`.
//!
//! The node-based potentials of `package::cch` bound a search whose labels
//! sit on directed edges with a metric over nodes, which cannot see turn
//! costs: on regional drives they reach about 98% of the path cost, and the
//! searches visit about seven times the path's edges. Here the CCH is built
//! on the turn graph instead (`wayfarer_package::turn_cch`: a vertex per
//! package edge, an arc per turn, in an order derived from the stored node
//! order). The topology is built from an open package when a host asks for
//! it, or a package stores its metrics (`wayfarer_package::turn_metric`),
//! which are then read in place and nothing is built. A matrix worth it
//! builds the metric it needs itself, for its own costs if they are no
//! stored column's ([`MatrixTurns`]).
//!
//! **Metric.** A turn `e → f` weighs `turn(e, f) + c(f)` (the "head" model:
//! vertex `e` stands for the end of edge `e`), with `turn` the package's
//! legacy turn cost (the cost the searches add, without a request's
//! transition costs, which only add) and `c` a stored cost column. A turn
//! the profile's simple restrictions ban, or onto an edge the column cannot
//! use, is infinite. A vehicle's complex (via-way) restrictions are banned
//! turns too, at copies of the edges they run over
//! ([`wayfarer_package::turn_cch::TurnStates`]). A walker's or cyclist's are
//! left out: they only remove paths, so the distances stay lower bounds, and
//! the potentials below stay consistent, which a bound taken over an edge's
//! copies is not: a route whose profile has such copies is bounded by the
//! node potentials. Weights are rounded down to f32, as the node metric's.
//!
//! **Potentials** (see [`TurnBounds`]), for a query whose costs are at least
//! `factor` times the column's on every edge (`package::search::potential_plan`):
//!
//! - forward, for a label on edge `e` (its cost includes `e`): `F(e)`, the
//!   distance from vertex `e` to the destination candidates, a candidate `d`
//!   starting at `offset(d) / factor - c(d)` (what finishing on `d` adds,
//!   less the arc into `d`'s share of `c(d)`), times `factor`;
//! - backward, for a label on edge `f` (its cost includes `f`): `B(f)`, the
//!   distance from the origin candidates to vertex `f` less `c(f)`, times
//!   `factor`: a lower bound on the cost of reaching the start of `f` and
//!   turning onto it.
//!
//! Both are clamped at 0 and are consistent: `F(e) <= turn(e, f) + q(f) +
//! F(f)` and `B(f) <= B(e) + q(e) + turn(e, f)` for the query's costs `q`.
//! The search averages them on a common state (the end of the forward
//! label's edge): `p_f(e) = (F(e) - (B(e) + q(e))) / 2` forward and
//! `p_b(f) = (B(f) - (q(f) + F(f))) / 2` backward; at every turn the two
//! sum to at most the turn's cost, which is what the bidirectional stop
//! needs.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use rayon::prelude::*;
use wayfarer_costing::turns::{self, StoredTurnMetric, TURN_COST_REVISION, node_graph};
use wayfarer_package::cch::CchArray;
use wayfarer_package::cch_push::customize_pushing;
use wayfarer_package::turn_cch::{
    DerivedOrder, TurnGraph, TurnStates, TurnTopology, derived_ranks,
};
use wayfarer_package::turn_metric::DirectedArcs;

use super::cch::{CompactMetric, NodesByRank, StoredMetric};
use super::turn_matrix::{TargetCache, Triangles, Unpacking};
use super::{SearchGraph, Sections};
use crate::query_pool::build_shared;

/// What [`RoutingPackage::prepare_turn_potentials`](crate::RoutingPackage::prepare_turn_potentials)
/// built, and how long it took.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct TurnPotentialStats {
    /// Turn-graph vertices: the package's edges, and a copy of one per
    /// restriction of several turns a path can be part of the way through.
    pub vertex_count: usize,
    /// Turns.
    pub turn_count: usize,
    /// Arcs of the CCH (turns and shortcuts).
    pub arc_count: usize,
    /// Elimination-tree height: the largest upward search space.
    pub elimination_tree_height: usize,
    /// Metrics customized so far.
    pub metric_count: usize,
    pub order_ms: f64,
    pub topology_ms: f64,
    /// Customization time summed over the metrics.
    pub customize_ms: f64,
    /// Topology, customization arrays and metrics in memory.
    pub heap_bytes: usize,
    /// Arcs of the first metric with a finite weight up (lower to higher
    /// rank), down, and either way.
    pub finite_arcs: [usize; 3],
}

/// The metrics' identity: a stored column under a profile's restrictions
/// and transition costs (barriers; a SAR request's left out).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct TurnMetricKey {
    pub column: usize,
    pub profile_bit: u16,
    pub transitions: Option<crate::transitions::Transitions>,
    /// The column with its destination-only edges unusable (a strict
    /// matrix pass's masked column, see `columns::DerivedValues::Masked`).
    pub masked: bool,
}

impl TurnMetricKey {
    /// The `column` of a metric of a request's own costs.
    pub(crate) const REQUEST: usize = usize::MAX;

    /// The key of `metric`, that of the requests of its profile; `None`
    /// without a stored column.
    pub(crate) fn of(g: &Sections<'_>, metric: StoredTurnMetric) -> Option<Self> {
        let profile_bit = g.profiles.bit(metric.profile);
        let transitions =
            crate::transitions::Transitions::of(&Default::default(), metric.profile, profile_bit);
        Some(Self {
            column: g.profiles.column(metric.profile)?,
            profile_bit,
            transitions: Some(transitions.without_sar()),
            masked: metric.masked,
        })
    }
}

/// The turn graph's order and elimination tree, and its metrics, customized
/// on first use. The topology is built for a customization and dropped after
/// it unless kept (see [`TurnPotentials::keep_topology`]): the metrics keep
/// only their finite arcs ([`CompactMetric`]), a fraction of the topology.
///
/// On a package that stores turn metrics ([`TurnPotentials::stored`]) the
/// order, the tree and those metrics are read in place, and the others are
/// built only once a host asks ([`TurnPotentials::build_missing`]).
pub(crate) struct TurnPotentials {
    /// The turn graph's vertices.
    states: Arc<TurnStates>,
    /// Vertex → rank.
    rank: Arc<CchArray<u32>>,
    /// Rank → vertex.
    node: Arc<NodesByRank>,
    /// By rank, the elimination-tree parent.
    parent: Arc<CchArray<u32>>,
    /// Whether a metric that isn't there is customized when asked for.
    build_missing: AtomicBool,
    topology: Mutex<Option<Arc<TurnTopology>>>,
    keep_topology: bool,
    stats: TurnPotentialStats,
    metrics: Mutex<Vec<(TurnMetricKey, Arc<StoredMetric<TurnMetricData>>)>>,
}

impl TurnPotentials {
    /// The turn graph of `g` in the order derived from its node order;
    /// `None` without a node order, or when the turns or the arcs outgrow
    /// 32-bit (31-bit) ids. `keep_topology`: keep the arcs for later
    /// customizations.
    pub(crate) fn build(g: &Sections<'_>, keep_topology: bool) -> Option<Self> {
        let states = Arc::new(turns::turn_states(g));
        let (topology, mut stats) = Self::build_topology(g, &states)?;
        let rank = Arc::new(CchArray::Built(topology.ranks()));
        stats.vertex_count = rank.len();
        Some(Self {
            states,
            node: Arc::new(NodesByRank::of(rank.clone())),
            rank,
            parent: Arc::new(CchArray::Built(topology.parents())),
            build_missing: AtomicBool::new(true),
            topology: Mutex::new(Some(Arc::new(topology))),
            keep_topology,
            stats,
            metrics: Mutex::default(),
        })
    }

    /// The metrics the package stores; `None` without any, or when they
    /// count another revision of the turn costs than this build's.
    pub(crate) fn stored(g: &Sections<'_>, keep_topology: bool) -> Option<Self> {
        let stored = g.turns;
        if stored.is_empty()
            || stored.revision != TURN_COST_REVISION
            || crate::debug::turn_order().is_some()
        {
            return None;
        }
        let states = Arc::new(turns::turn_states(g));
        if states.vertex_count() != stored.rank.len() {
            return None;
        }
        // SAFETY (here and below): the package outlives its potentials (see
        // `CchTopology::build`).
        let rank = Arc::new(unsafe { CchArray::stored(stored.rank) });
        let parent = Arc::new(unsafe { CchArray::stored(stored.parent) });
        let node = Arc::new(NodesByRank::of(rank.clone()));
        let metrics = turns::stored_metrics(g)
            .into_iter()
            .filter_map(|metric| {
                let (up, down) = stored.metric(metric.bit(g)?)?;
                let key = TurnMetricKey::of(g, metric)?;
                let arcs = unsafe { (up.stored(), down.stored()) };
                let data = TurnMetricData {
                    base: OnceLock::new(),
                    compact: CompactMetric::new(
                        arcs,
                        states.clone(),
                        rank.clone(),
                        node.clone(),
                        parent.clone(),
                    ),
                    triangles: OnceLock::new(),
                    targets: TargetCache::new(MATRIX_TARGET_BYTES),
                };
                Some((key, Arc::new(StoredMetric::ready(data))))
            })
            .collect();
        Some(Self {
            stats: TurnPotentialStats {
                vertex_count: rank.len(),
                ..Default::default()
            },
            states,
            rank,
            node,
            parent,
            build_missing: AtomicBool::new(false),
            topology: Mutex::new(None),
            keep_topology,
            metrics: Mutex::new(metrics),
        })
    }

    /// From now on, customizes a metric that isn't there when it is asked
    /// for: a package's stored ones alone don't.
    pub(crate) fn build_missing(&self) {
        self.build_missing.store(true, Relaxed);
    }

    /// Whether `key`'s metric is there.
    pub(crate) fn has(&self, key: TurnMetricKey) -> bool {
        self.metrics.lock().is_ok_and(|metrics| {
            metrics
                .iter()
                .any(|(known, slot)| *known == key && slot.built().is_some())
        })
    }

    /// The topology, and its statistics.
    fn build_topology(
        g: &Sections<'_>,
        states: &TurnStates,
    ) -> Option<(TurnTopology, TurnPotentialStats)> {
        #[cfg(test)]
        wayfarer_package::cch::use_small_batches();
        let started = crate::clock::Stopwatch::start();
        let node_rank = g.cch_ranks()?;
        let graph = node_graph(g);
        let order = match crate::debug::turn_order().as_deref() {
            Some("tail") => DerivedOrder::Tail,
            _ => DerivedOrder::Head,
        };
        let turns = TurnGraph::build(&graph, states)?;
        let ranks = derived_ranks(&graph, &node_rank, order, states);
        drop(node_rank);
        let order_ms = started.elapsed_ms();
        let topology = TurnTopology::build(turns, ranks)?;
        let stats = TurnPotentialStats {
            vertex_count: states.vertex_count(),
            turn_count: topology.turn_count,
            arc_count: topology.arcs.arc_count(),
            elimination_tree_height: topology.levels.count(),
            order_ms,
            topology_ms: started.elapsed_ms() - order_ms,
            ..Default::default()
        };
        Some((topology, stats))
    }

    /// The topology, built again if it was dropped.
    fn topology(&self, g: &Sections<'_>) -> Option<Arc<TurnTopology>> {
        let mut held = self.topology.lock().ok()?;
        if held.is_none() {
            *held = Some(Arc::new(Self::build_topology(g, &self.states)?.0));
        }
        held.clone()
    }

    /// Drops the topology after a customization, unless it is kept or
    /// someone else still holds it (see [`Self::hold_topology`]).
    fn release_topology(&self) {
        if !self.keep_topology
            && let Ok(mut held) = self.topology.lock()
            && held.as_ref().is_some_and(|t| Arc::strong_count(t) == 1)
        {
            *held = None;
        }
    }

    /// Drops the topology once a [`Self::hold_topology`] handle is gone.
    pub(crate) fn release_after_hold(&self) {
        self.release_topology();
    }

    /// Keeps the topology while the returned handle lives, so that several
    /// customizations in a row build it once.
    pub(crate) fn hold_topology(&self, g: &Sections<'_>) -> Option<Arc<TurnTopology>> {
        self.topology(g)
    }

    /// The metric of stored column `key.column` under `key.profile_bit`'s
    /// restrictions, customized on first use; `None` without that column, or
    /// when it would have to be and nothing asked for it
    /// ([`Self::build_missing`]).
    pub(crate) fn metric(&self, g: &SearchGraph<'_>, key: TurnMetricKey) -> Option<TurnMetric> {
        g.edge_cost
            .get(key.column * g.edge_count..(key.column + 1) * g.edge_count)?;
        let slot = {
            let mut metrics = self.metrics.lock().ok()?;
            match metrics.iter().find(|(k, _)| *k == key) {
                Some((_, slot)) => slot.clone(),
                None if !self.build_missing.load(Relaxed) => return None,
                None => {
                    let slot = Arc::new(StoredMetric::default());
                    metrics.push((key, slot.clone()));
                    slot
                }
            }
        };
        if slot.built().is_none() {
            let topology = self.topology(g)?;
            slot.get_or_build(|| {
                build_shared(|| self.customize(g, &topology, base_costs(g, key), key))
            });
            drop(topology);
            self.release_topology();
        }
        Some(TurnMetric { slot, key })
    }

    /// Bytes of the targets kept for later matrices (see [`TargetCache`]).
    pub(crate) fn matrix_target_bytes(&self) -> usize {
        self.metrics.lock().map_or(0, |metrics| {
            (metrics.iter())
                .filter_map(|(_, slot)| slot.built())
                .map(|(data, _)| data.targets.heap_bytes())
                .sum()
        })
    }

    /// Drops the targets kept for later matrices.
    pub(crate) fn forget_matrix_targets(&self) {
        if let Ok(metrics) = self.metrics.lock() {
            for (data, _) in metrics.iter().filter_map(|(_, slot)| slot.built()) {
                data.targets.clear();
            }
        }
    }

    /// The metric of edge costs `base`, for one request's; not kept here.
    /// `key` gives its restrictions and transition costs.
    fn metric_of(
        &self,
        g: &SearchGraph<'_>,
        base: Vec<f32>,
        key: TurnMetricKey,
    ) -> Option<TurnMetric> {
        let topology = self.topology(g)?;
        let data = self.customize(g, &topology, CchArray::Built(base), key);
        drop(topology);
        self.release_topology();
        Some(TurnMetric {
            slot: Arc::new(StoredMetric::ready(data)),
            key,
        })
    }

    /// `topology` customized on `base` under `key`'s restrictions and
    /// transition costs.
    fn customize(
        &self,
        g: &SearchGraph<'_>,
        topology: &TurnTopology,
        base: CchArray<f32>,
        key: TurnMetricKey,
    ) -> TurnMetricData {
        let barriers = key.transitions.map(|transitions| transitions.gate_s());
        let (up, down) = customize_pushing(&topology.arcs, &topology.levels, |e, add| {
            turns::turns_of(g, &self.states, &base, key.profile_bit, barriers, e, add);
        })
        .expect("the topology of the package's turns");
        TurnMetricData {
            base: OnceLock::from(base),
            compact: CompactMetric::new(
                DirectedArcs::both(&topology.arcs, up, down),
                self.states.clone(),
                self.rank.clone(),
                self.node.clone(),
                self.parent.clone(),
            ),
            triangles: OnceLock::new(),
            targets: TargetCache::new(MATRIX_TARGET_BYTES),
        }
    }

    /// Statistics: the topology's, and the metrics customized so far.
    pub(crate) fn stats(&self) -> TurnPotentialStats {
        let mut stats = self.stats.clone();
        stats.heap_bytes = self.states.heap_bytes()
            + self.rank.heap_bytes()
            + self.node.heap_bytes()
            + self.parent.heap_bytes()
            + self
                .topology
                .lock()
                .ok()
                .and_then(|held| held.as_ref().map(|t| t.heap_bytes()))
                .unwrap_or(0);
        if let Ok(metrics) = self.metrics.lock() {
            for (_, slot) in metrics.iter() {
                if let Some((data, ms)) = slot.built() {
                    let metric = &data.compact;
                    stats.heap_bytes += data.heap_bytes();
                    if stats.metric_count == 0 {
                        stats.finite_arcs = [metric.up.head.len(), metric.down.head.len(), 0];
                    }
                    stats.metric_count += 1;
                    stats.customize_ms += ms;
                }
            }
        }
        stats
    }
}

/// The cost of turn `e → f` the metric counts: the legacy turn cost plus
/// `transitions`.
#[inline]
pub(crate) fn turn_cost(
    g: &SearchGraph<'_>,
    transitions: Option<crate::transitions::Transitions>,
    e: u32,
    f: u32,
) -> f64 {
    let turn = g.legacy_turn_cost(e, f);
    match transitions {
        Some(transitions) => turn + transitions.cost(g, e, f),
        None => turn,
    }
}

/// The bytes of searched targets each metric keeps for later matrices: about
/// 1,500 targets of a regional package (some 42 KB each on Małopolskie).
const MATRIX_TARGET_BYTES: usize = 64 << 20;

/// A turn metric's compact arcs, and their unpacking once a matrix needs it.
pub(crate) struct TurnMetricData {
    /// The edge costs it was customized from (see [`base_costs`]).
    base: OnceLock<CchArray<f32>>,
    compact: CompactMetric,
    triangles: OnceLock<Triangles>,
    /// The targets matrices on it searched.
    targets: TargetCache,
}

impl TurnMetricData {
    /// Bytes of heap, the kept targets aside.
    fn heap_bytes(&self) -> usize {
        self.compact.heap_bytes()
            + self.triangles.get().map_or(0, Triangles::heap_bytes)
            + self.base.get().map_or(0, CchArray::heap_bytes)
    }
}

/// A customized turn metric, kept alive while a search uses it.
#[derive(Clone)]
pub(crate) struct TurnMetric {
    slot: Arc<StoredMetric<TurnMetricData>>,
    key: TurnMetricKey,
}

impl TurnMetric {
    fn data(&self) -> &TurnMetricData {
        self.slot
            .built()
            .expect("customized before it is handed out")
            .0
    }

    pub(crate) fn metric(&self) -> &CompactMetric {
        &self.data().compact
    }

    /// The metric's key.
    pub(crate) fn key(&self) -> TurnMetricKey {
        self.key
    }

    /// What unpacking the metric's arcs takes (call it outside parallel work
    /// on the metric: its first use runs on rayon itself).
    pub(crate) fn unpacking<'a>(&'a self, g: &'a SearchGraph<'a>) -> Unpacking<'a> {
        let data = self.data();
        Unpacking {
            g,
            triangles: (data.triangles)
                .get_or_init(|| build_shared(|| Triangles::new(&data.compact))),
            base: self.base(g),
            profile_bit: self.key.profile_bit,
            transitions: self.key.transitions,
        }
    }

    /// The targets of earlier matrices on it.
    pub(crate) fn targets(&self) -> &TargetCache {
        &self.data().targets
    }

    /// The edge costs the metric was customized from.
    pub(crate) fn base(&self, g: &SearchGraph<'_>) -> &[f32] {
        self.data().base.get_or_init(|| base_costs(g, self.key))
    }
}

/// A package's turn potentials, built on first use.
#[derive(Default)]
pub(crate) struct TurnCache {
    ready: OnceLock<Option<Arc<TurnPotentials>>>,
    /// Whether the topology is kept after customizations.
    pub keep_topology: bool,
}

impl TurnCache {
    /// The potentials if they have been built (never builds them).
    pub(crate) fn built(&self) -> Option<&Arc<TurnPotentials>> {
        self.ready.get().and_then(Option::as_ref)
    }

    /// Builds the topology on the first call.
    pub(crate) fn prepare(&self, g: &Sections<'_>) -> Option<&Arc<TurnPotentials>> {
        self.ready
            .get_or_init(|| {
                build_shared(|| {
                    TurnPotentials::stored(g, self.keep_topology)
                        .or_else(|| TurnPotentials::build(g, self.keep_topology))
                })
                .map(Arc::new)
            })
            .as_ref()
    }

    /// The potentials a search may use: the package's stored ones, or those
    /// a host had built.
    pub(crate) fn for_search(&self, g: &Sections<'_>) -> Option<&Arc<TurnPotentials>> {
        if g.turns.is_empty() || g.turns.revision != TURN_COST_REVISION {
            return self.built();
        }
        self.prepare(g)
    }
}

/// The edge costs `key`'s metric is customized from: its stored column, read
/// in place, or a copy with the destination-only edges masked.
pub(crate) fn base_costs(g: &SearchGraph<'_>, key: TurnMetricKey) -> CchArray<f32> {
    if key.masked {
        return CchArray::Built(turns::metric_costs(g, key.column, true));
    }
    let stored = &g.edge_cost[key.column * g.edge_count..(key.column + 1) * g.edge_count];
    // SAFETY: the package outlives its potentials (see
    // `CchTopology::build`).
    unsafe { CchArray::stored(stored) }
}

/// The turn potentials matrices had built for themselves: a matrix whose
/// search takes longer than building them is answered from them instead,
/// where the package stores none and no host prepared them. Searches of
/// routes don't use them.
pub(crate) struct MatrixTurns {
    /// `None` inside when the package has no node order or too many turns.
    potentials: Mutex<Arc<StoredMetric<Option<TurnPotentials>>>>,
    /// The metrics of the last requests whose costs are not a stored
    /// column's, the latest first.
    requests: Mutex<Vec<TurnMetric>>,
    /// Per metric of a stored column that isn't there, how long matrices
    /// have been searched without it, in microseconds of one core.
    searched: Mutex<Vec<(TurnMetricKey, f64)>>,
    /// The most bytes building them may take (see
    /// [`RoutingPackage::set_matrix_preparation_limit`](crate::RoutingPackage::set_matrix_preparation_limit)).
    pub limit: AtomicUsize,
}

/// The memory building a metric takes at its peak, per edge of the package:
/// about 290 bytes on Małopolskie, 390 on Czechia and 400 on Poland.
const PEAK_BYTES_PER_EDGE: usize = 420;
/// The core time building the topology, a metric and its unpacking takes,
/// per edge, driving and on foot (on Małopolskie; walks use most roads both
/// ways).
const BUILD_US_PER_EDGE: [f64; 2] = [3.0, 5.0];
/// Metrics kept of requests with their own costs: a strict and a relaxed
/// matrix pass's.
const REQUEST_METRICS: usize = 2;

impl MatrixTurns {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            potentials: Mutex::default(),
            requests: Mutex::default(),
            searched: Mutex::default(),
            limit: AtomicUsize::new(limit),
        }
    }

    /// Whether a metric may be built instead of a search of `effort_us`, in
    /// microseconds of one core.
    pub(crate) fn pays(&self, g: &Sections<'_>, walks: bool, effort_us: f64) -> bool {
        g.edge_count.saturating_mul(PEAK_BYTES_PER_EDGE) <= self.limit.load(Relaxed)
            && effort_us > g.edge_count as f64 * BUILD_US_PER_EDGE[usize::from(walks)]
    }

    /// [`Self::pays`] for `key`'s metric, with the matrices searched without
    /// it so far: many small matrices pay for it too. If not, this one's
    /// search is added to theirs.
    pub(crate) fn pays_by_now(
        &self,
        g: &Sections<'_>,
        key: TurnMetricKey,
        walks: bool,
        effort_us: f64,
    ) -> bool {
        let Ok(mut searched) = self.searched.lock() else {
            return false;
        };
        let at = match searched.iter().position(|(known, _)| *known == key) {
            Some(at) => at,
            None => {
                searched.push((key, 0.0));
                searched.len() - 1
            }
        };
        let total = searched[at].1 + effort_us;
        let pays = self.pays(g, walks, total);
        searched[at].1 = if pays { 0.0 } else { total };
        pays
    }

    fn slot(&self) -> Option<Arc<StoredMetric<Option<TurnPotentials>>>> {
        Some(self.potentials.lock().ok()?.clone())
    }

    /// `key`'s metric, if it has been built.
    pub(crate) fn built(&self, g: &SearchGraph<'_>, key: TurnMetricKey) -> Option<TurnMetric> {
        let slot = self.slot()?;
        let (turns, _) = slot.built()?;
        turns
            .as_ref()
            .filter(|turns| turns.has(key))?
            .metric(g, key)
    }

    /// The metrics of `keys`, built in one go and kept for later matrices.
    pub(crate) fn build(&self, g: &SearchGraph<'_>, keys: &[TurnMetricKey]) {
        let Some(slot) = self.slot() else {
            return;
        };
        let turns = slot.get_or_build(|| build_shared(|| TurnPotentials::build(g, false)));
        if let Some(turns) = turns {
            let hold = turns.hold_topology(g);
            for key in keys {
                turns.metric(g, *key);
            }
            drop(hold);
            turns.release_after_hold();
        }
    }

    /// The metric of a request's own edge costs `base` under `key`'s
    /// restrictions and transition costs: an earlier request's if it had the
    /// same, or, if `build`, a new one, kept in the older one's place.
    pub(crate) fn request_metric(
        &self,
        g: &SearchGraph<'_>,
        base: impl FnOnce() -> Vec<f32>,
        key: TurnMetricKey,
        build: bool,
    ) -> Option<TurnMetric> {
        let known = self.requests.lock().ok()?.clone();
        if known.is_empty() && !build {
            return None;
        }
        let base = base();
        let same = |metric: &TurnMetric| {
            metric.key == key
                && (metric.base(g).par_iter().with_min_len(1 << 14))
                    .zip(&base)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
        };
        let found = known.into_iter().find(same);
        if found.is_none() && !build {
            return None;
        }
        let keep = |metric: &TurnMetric| {
            if let Ok(mut requests) = self.requests.lock() {
                requests.retain(|kept| !Arc::ptr_eq(&kept.slot, &metric.slot));
                requests.truncate(REQUEST_METRICS - 1);
                requests.insert(0, metric.clone());
            }
        };
        let metric = match found {
            Some(metric) => metric,
            None => {
                // Before the new one takes memory.
                (self.requests.lock().ok()?).truncate(REQUEST_METRICS - 1);
                let slot = self.slot()?;
                let turns = slot.get_or_build(|| build_shared(|| TurnPotentials::build(g, false)));
                let turns = turns.as_ref()?;
                build_shared(|| turns.metric_of(g, base, key))?
            }
        };
        keep(&metric);
        Some(metric)
    }

    /// Bytes held.
    pub(crate) fn heap_bytes(&self) -> usize {
        let kept = self.slot().map_or(0, |slot| {
            slot.built()
                .and_then(|(turns, _)| turns.as_ref())
                .map_or(0, |turns| {
                    turns.stats().heap_bytes + turns.matrix_target_bytes()
                })
        });
        let requests = (self.requests.lock()).map_or(0, |requests| {
            requests.iter().map(|r| r.data().heap_bytes()).sum()
        });
        kept + requests
    }

    /// Drops them; a matrix still using them keeps them until it ends.
    pub(crate) fn forget(&self) {
        if let Ok(mut potentials) = self.potentials.lock() {
            *potentials = Arc::default();
        }
        if let Ok(mut requests) = self.requests.lock() {
            requests.clear();
        }
    }
}
