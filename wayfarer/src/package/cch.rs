//! CCH lower-bound potentials ("CH-potentials", Strasser and Zeitz) for the
//! edge-based A* of `package::search`.
//!
//! Built from an open package on first use: the topology by the first search,
//! each stored column's metric by the first search on that column
//! ([`RoutingPackage::prepare_potentials`](super::RoutingPackage::prepare_potentials)
//! builds all of them). The topology build and the customization are
//! `wayfarer_package::cch`'s, which the compiler can run too; this module
//! keeps them per package and evaluates the potentials:
//!
//! 1. **Order.** The package stores the node order (`Section::CchRank`, by
//!    nested dissection of the node graph; see `wayfarer_package::cch_order`,
//!    which the compiler runs).
//! 2. **Topology.** For each node by rank, its lowest upward neighbour `u`
//!    inherits its other upward neighbours; `u` is its elimination-tree
//!    parent. Arcs are stored once (lower → higher rank) with a weight per
//!    direction. Built in one pass in rank order: a node's upward list is
//!    final once its children (lower ranks) have been eliminated, so it is
//!    appended to the arc array directly.
//! 3. **Customization** per stored cost column: arcs start at the least column
//!    cost of the edges they stand for (turn costs left out, which keeps the
//!    metric a lower bound: turn costs are never negative), then every lower
//!    triangle is relaxed, node by node in elimination-tree level order, in
//!    parallel within a level ("pull": a node writes only its own arcs);
//!    above the last wide level, each node as soon as its children are done
//!    (see `CchTopology::customize`).
//!    Weights are f32 rounded *down* from f64 sums, so every stored weight
//!    respects its lower triangles exactly and the up-down distances are exact
//!    shortest distances of a metric no higher than the column.
//!
//!    A package can store the metrics of its columns, less every arc that has
//!    a detour through higher nodes costing no more
//!    (`wayfarer_package::search_arcs`): the distances are the same, over a
//!    fifth of the arcs. Then steps 2 and 3 happen only for a column it
//!    doesn't store, or a request's own costs.
//! 4. **Potential.** From the targets, an elimination-tree walk over their
//!    ancestors gives `B(y)`, the least down-path cost from `y` to a target;
//!    then `pot(v) = min(B(v), min over upward arcs (v, y) of w(v, y) +
//!    pot(y))`, memoised along `v`'s elimination-tree path (its upward search
//!    space), top down. `pot` is the exact node-level distance to the targets
//!    under the metric, hence admissible for the edge-based search. On a
//!    metric of plain costs it is consistent too; one that counts turn
//!    floors is tighter and not consistent (see [`CchMetric`]). On stored
//!    search arcs the walks follow the arcs instead of the elimination tree,
//!    which reaches fewer nodes.

use std::cell::RefCell;

use std::ops::Deref;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

use rayon::prelude::*;
use rustc_hash::FxHashMap;
pub(crate) use wayfarer_package::cch::CustomizationArrays;
use wayfarer_package::cch::{CchArcs, CchArray, CchGraph, NO_NODE};
use wayfarer_package::search_arcs::SearchArcs;
use wayfarer_package::turn_cost;
pub(crate) use wayfarer_package::turn_metric::DirectedArcs;

#[cfg(test)]
use wayfarer_package::cch_order::is_permutation;
#[cfg(feature = "experimental-regions")]
use wayfarer_package::{
    bundle_portals::{AncestorRun, Ancestors},
    read_ahead::ReadAhead,
};

use super::Sections;
use super::columns::MetricKey;
use crate::query_pool::{Builds, build_shared};

#[cfg(test)]
use wayfarer_package::cch::{UP_BIT, source_blocks};
/// Safety factor on potentials against f64 rounding in path sums (a
/// consistent potential scaled by a factor below 1 stays consistent).
pub(crate) const POTENTIAL_MARGIN: f64 = 1.0 - 1e-9;

/// What [`RoutingPackage::prepare_potentials`](super::RoutingPackage::prepare_potentials)
/// built, and how long it took.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct PotentialStats {
    pub node_count: usize,
    pub arc_count: usize,
    /// Elimination-tree height: the largest upward search space.
    pub elimination_tree_height: usize,
    /// Stored cost columns customized (all of them once
    /// [`RoutingPackage::prepare_potentials`](super::RoutingPackage::prepare_potentials)
    /// returns: searches customize a column on first use).
    pub column_count: usize,
    pub order_ms: f64,
    pub topology_ms: f64,
    /// Customization time summed over the columns.
    pub customize_ms: f64,
    /// Topology and metrics in memory, without the per-search scratch
    /// (24 bytes per node and direction, allocated by the first search that
    /// uses the potentials on a pooled search state).
    pub heap_bytes: usize,
}

/// The metric-independent part: order, arcs, elimination tree
/// ([`CchArcs`], which it derefs to).
pub(crate) struct CchTopology {
    arcs: CchArcs,
    /// The arrays only customization reads, built with the topology. Unless
    /// the topology keeps them ([`Self::keep_customization_arrays`]), each
    /// customization drops them when it ends and no other one is running,
    /// and the next one builds them again from the package.
    customization: Mutex<Option<Arc<CustomizationArrays>>>,
    keep_customization: bool,
}

/// One customized metric, with the hierarchy its searches walk.
pub(crate) struct CchMetric {
    arcs: MetricArcs,
    /// Whether the weights count the edges' turn floors
    /// ([`wayfarer_package::turn_cost`]). Such a metric bounds costs with
    /// turns from below, more tightly, but its node potentials are not
    /// consistent from edge to edge.
    floors: bool,
    /// Unique in the process, so that a potential's memo can name the
    /// metric it was computed on (see [`PotentialScratch`]).
    id: u64,
}

/// A metric's arcs.
enum MetricArcs {
    /// Every arc of a topology: per arc, the weight lower → higher rank
    /// (`up`) and higher → lower (`down`).
    Topology {
        topology: Arc<CchTopology>,
        up: CchArray<f32>,
        down: CchArray<f32>,
    },
    /// The arcs a package stores for searches; node ids are ranks.
    Search(SearchArcs<'static>),
}

impl CchMetric {
    fn new(arcs: MetricArcs, floors: bool) -> Self {
        Self {
            arcs,
            floors,
            id: NEXT_METRIC_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// Whether the weights count turn floors.
    pub(crate) fn has_floors(&self) -> bool {
        self.floors
    }

    /// The nodes of the hierarchy.
    pub(crate) fn node_count(&self) -> usize {
        match &self.arcs {
            MetricArcs::Topology { topology, .. } => topology.node_count(),
            MetricArcs::Search(arcs) => arcs.node_count(),
        }
    }

    /// The rank of `node`.
    #[inline]
    fn rank(&self, node: u32) -> u32 {
        match &self.arcs {
            MetricArcs::Topology { topology, .. } => topology.order.rank(node),
            MetricArcs::Search(_) => node,
        }
    }

    /// The node of rank `rank`.
    #[inline]
    fn node(&self, rank: u32) -> u32 {
        match &self.arcs {
            MetricArcs::Topology { topology, .. } => topology.order.node(rank),
            MetricArcs::Search(_) => rank,
        }
    }

    /// Bytes of heap the weights hold (none when stored), the topology left
    /// out.
    fn heap_bytes(&self) -> usize {
        match &self.arcs {
            MetricArcs::Topology { up, down, .. } => up.heap_bytes() + down.heap_bytes(),
            MetricArcs::Search(_) => 0,
        }
    }

    /// Whether the metric is on stored search arcs.
    #[cfg(test)]
    pub(crate) fn on_search_arcs(&self) -> bool {
        matches!(self.arcs, MetricArcs::Search(_))
    }

    /// The weights up and down, by arc of the topology (tests).
    #[cfg(test)]
    pub(crate) fn weights(&self) -> (&[f32], &[f32]) {
        match &self.arcs {
            MetricArcs::Topology { up, down, .. } => (up, down),
            MetricArcs::Search(_) => panic!("the metric is on search arcs"),
        }
    }

    /// The search from `node` up the hierarchy: (rank, distance) into
    /// `out`, by rank, of every node an up-down shortest path from it can
    /// turn at; `down`: with the weights higher → lower, the way down from
    /// there to `node`.
    fn search_up(&self, node: u32, down: bool, out: &mut Vec<(u32, f64)>) {
        match &self.arcs {
            MetricArcs::Topology {
                topology,
                up,
                down: down_weights,
            } => elimination_search(topology, node, if down { down_weights } else { up }, out),
            MetricArcs::Search(arcs) => arcs.search_up(node, down, out),
        }
    }
}

/// The next [`CchMetric::id`].
static NEXT_METRIC_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The metric of every stored column, and the topology.
pub(crate) struct CchPotentials {
    /// Built with the potentials, unless the package stores search arcs:
    /// then by the first customization, if any (see [`Self::topology`]).
    /// `None` when the package can have none.
    topology: StoredMetric<Option<Arc<CchTopology>>>,
    /// See [`CchTopology::keep_customization_arrays`].
    keep_customization: bool,
    /// By stored column, customized on first use (see [`Self::stored_metric`]).
    metrics: Vec<StoredMetric>,
    node_count: usize,
    /// The topology's part of [`Self::stats`], once it is built.
    topology_stats: OnceLock<PotentialStats>,
    /// Metrics of profiles' own costs (`columns::metric_costs`), customized
    /// on first use, least recently used first.
    own: Mutex<Vec<(MetricKey, Arc<OwnMetric>)>>,
    /// The own metrics being customized.
    own_builds: Builds<MetricKey>,
}

/// Own metrics kept customized (see [`CchPotentials::own_metric`]).
const OWN_METRIC_CAPACITY: usize = 4;

/// A metric customized from per-edge costs other than a stored column's,
/// with those costs.
pub(crate) struct OwnMetric {
    pub costs: Vec<f32>,
    pub metric: CchMetric,
}

/// A stored column's metric, customized by the first search that needs it.
///
/// Customization runs in parallel on rayon. A thread that finds another one
/// customizing waits for it. The customizing thread itself can come back
/// here while it waits for its parallel work, when rayon runs another search
/// on it (cells of a matrix): it then customizes a copy, since waiting would
/// never end, and the first metric stored wins. The two are the same bits
/// (customization does not depend on the order of its parallel work).
pub(crate) struct StoredMetric<M = CchMetric> {
    /// The metric and its customization time, milliseconds.
    ready: OnceLock<(M, f64)>,
    /// The thread customizing it, if any.
    building: Mutex<Option<std::thread::ThreadId>>,
    built: Condvar,
}

impl<M> Default for StoredMetric<M> {
    fn default() -> Self {
        Self {
            ready: OnceLock::new(),
            building: Mutex::new(None),
            built: Condvar::new(),
        }
    }
}

impl<M> StoredMetric<M> {
    /// The metric, built by `build` on first use (see the type's docs on
    /// threads).
    pub(crate) fn get_or_build(&self, build: impl FnOnce() -> M) -> &M {
        if let Some((metric, _)) = self.ready.get() {
            return metric;
        }
        let me = std::thread::current().id();
        let owner = {
            let mut building = self.building.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some((metric, _)) = self.ready.get() {
                    return metric;
                }
                match *building {
                    Some(other) if other != me => {
                        building = self
                            .built
                            .wait(building)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                    Some(_) => break false,
                    None => {
                        *building = Some(me);
                        break true;
                    }
                }
            }
        };
        // Clears `building` and wakes the waiters when this returns, or
        // unwinds: one of them then customizes.
        let _done = owner.then_some(Built(self));
        let started = crate::clock::Stopwatch::start();
        let metric = build();
        let _ = self.ready.set((metric, started.elapsed_ms()));
        &self.ready.get().expect("a metric is stored").0
    }
}

impl<M> StoredMetric<M> {
    /// `metric`, as built already.
    pub(crate) fn ready(metric: M) -> Self {
        Self {
            ready: OnceLock::from((metric, 0.0)),
            ..Self::default()
        }
    }

    /// The metric and its build time (milliseconds), once built.
    pub(crate) fn built(&self) -> Option<(&M, f64)> {
        self.ready.get().map(|(metric, ms)| (metric, *ms))
    }
}

/// See [`StoredMetric::get_or_customize`].
struct Built<'a, M>(&'a StoredMetric<M>);

impl<M> Drop for Built<'_, M> {
    fn drop(&mut self) {
        *self
            .0
            .building
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.0.built.notify_all();
    }
}

impl CchPotentials {
    /// The topology, the package's own or built on first use; `None` when
    /// it can have none (see [`CchTopology::build`]).
    pub(crate) fn topology(&self, g: &Sections<'_>) -> Option<&Arc<CchTopology>> {
        self.topology
            .get_or_build(|| {
                let (mut topology, stats) = build_shared(|| CchTopology::build(g))?;
                topology.keep_customization_arrays(self.keep_customization);
                let _ = self.topology_stats.set(stats);
                Some(Arc::new(topology))
            })
            .as_ref()
    }

    /// The metric of stored column `column`: the package's own, else
    /// customized on first use; `None` when the package has no such column.
    pub(crate) fn stored_metric(&self, g: &Sections<'_>, column: usize) -> Option<&CchMetric> {
        let metric = self.metrics.get(column)?;
        if let Some((metric, _)) = metric.built() {
            return Some(metric);
        }
        if let Some(stored) = self.metric_in_package(g, column) {
            return Some(&metric.ready.get_or_init(|| (stored, 0.0)).0);
        }
        let cost = g
            .edge_cost
            .get(column * g.edge_count..(column + 1) * g.edge_count)?;
        let topology = self.topology(g)?;
        Some(metric.get_or_build(|| build_shared(|| topology.customize(g, cost))))
    }

    /// The metric the package stores for `column`: its search arcs, else its
    /// weights when it stores the topology they are on.
    fn metric_in_package(&self, g: &Sections<'_>, column: usize) -> Option<CchMetric> {
        if let Some(arcs) = g.stored_search_arcs(column) {
            // SAFETY: the package outlives its potentials (see
            // `CchTopology::build`).
            let arcs = unsafe { arcs.extend_lifetime() };
            return Some(CchMetric::new(MetricArcs::Search(arcs), true));
        }
        let (up, down) = g.stored_cch_metric(column)?;
        let topology = self.topology(g)?;
        topology.first_up.is_stored().then(|| {
            // SAFETY: as above.
            let (up, down) = unsafe { (CchArray::stored(up), CchArray::stored(down)) };
            let arcs = MetricArcs::Topology {
                topology: topology.clone(),
                up,
                down,
            };
            CchMetric::new(arcs, false)
        })
    }

    /// What a potential from or towards any of `nodes` reads of the package
    /// before its first value, by stored column, joined where at most `gap`
    /// arcs (or words of search arcs) lie between two parts. Nothing for a
    /// column whose hierarchy the package doesn't store, or with more arcs
    /// than a run can name.
    #[cfg(feature = "experimental-regions")]
    pub(crate) fn stored_ancestors(
        &self,
        g: &Sections<'_>,
        nodes: &[u32],
        gap: u32,
    ) -> Vec<Ancestors> {
        let mut found = Vec::new();
        let mut on_topology = 0;
        for column in 0..self.stored_column_count() {
            let columns = 1 << column;
            match g.stored_search_arcs(column) {
                Some(arcs) => found.extend(
                    search_ancestor_runs(&arcs, nodes, gap).map(|runs| Ancestors { columns, runs }),
                ),
                None if g.stored_cch_metric(column).is_some() => on_topology |= columns,
                None => {}
            }
        }
        if on_topology != 0
            && let Some(topology) = self.topology(g).filter(|t| t.first_up.is_stored())
        {
            found.extend(topology.ancestor_runs(nodes, gap).map(|runs| Ancestors {
                columns: on_topology,
                runs,
            }));
        }
        found
    }

    /// The package's stored cost columns.
    pub(crate) fn stored_column_count(&self) -> usize {
        self.metrics.len()
    }

    /// The topology's statistics, once it is built, and those of the stored
    /// columns' metrics used so far.
    pub(crate) fn stats(&self) -> PotentialStats {
        let mut stats = self.topology_stats.get().cloned().unwrap_or_default();
        stats.node_count = self.node_count;
        if let Some((Some(topology), _)) = self.topology.built() {
            stats.heap_bytes = topology.heap_bytes();
        }
        for (metric, ms) in self.metrics.iter().filter_map(StoredMetric::built) {
            stats.column_count += 1;
            stats.customize_ms += ms;
            stats.heap_bytes += metric.heap_bytes();
        }
        stats
    }
}

impl CchPotentials {
    /// Bytes held by the own metrics kept: their costs and customized
    /// weights.
    pub(crate) fn own_metric_bytes(&self) -> usize {
        self.own.lock().map_or(0, |own| {
            own.iter()
                .map(|(_, own)| own.costs.len() * 4 + own.metric.heap_bytes())
                .sum()
        })
    }

    /// Drops the least recently used own metric; false when none is kept.
    /// A search still using it keeps it until it ends.
    pub(crate) fn evict_own_metric(&self) -> bool {
        self.own.lock().is_ok_and(|mut own| {
            let any = !own.is_empty();
            if any {
                own.remove(0);
            }
            any
        })
    }

    /// The own metric of `key` if it is kept, now the last to be dropped.
    fn kept_own_metric(&self, key: MetricKey) -> Option<Arc<OwnMetric>> {
        let mut own = self.own.lock().ok()?;
        let at = own.iter().position(|(k, _)| *k == key)?;
        let entry = own.remove(at);
        let metric = entry.1.clone();
        own.push(entry);
        Some(metric)
    }

    /// The metric of `key`, customized from `costs()` on a miss; `None` when
    /// the package can have no topology.
    pub(crate) fn own_metric(
        &self,
        g: &Sections<'_>,
        key: MetricKey,
        costs: impl FnOnce() -> Vec<f32> + Send,
    ) -> Option<Arc<OwnMetric>> {
        if let Some(metric) = self.kept_own_metric(key) {
            return Some(metric);
        }
        let turn = self.own_builds.turn(key);
        if turn.is_some()
            && let Some(metric) = self.kept_own_metric(key)
        {
            return Some(metric);
        }
        let metric = build_shared(|| self.customize(g, costs()).map(Arc::new))?;
        if let Ok(mut own) = self.own.lock() {
            if let Some(at) = own.iter().position(|(k, _)| *k == key) {
                return Some(own[at].1.clone());
            }
            if own.len() >= OWN_METRIC_CAPACITY {
                own.remove(0);
            }
            own.push((key, metric.clone()));
        }
        Some(metric)
    }

    /// A metric customized from `costs` (one per package edge, infinite =
    /// unusable); `None` when the package can have no topology.
    pub(crate) fn customize(&self, g: &Sections<'_>, costs: Vec<f32>) -> Option<OwnMetric> {
        let metric = self.topology(g)?.customize(g, &costs);
        Some(OwnMetric { costs, metric })
    }
}

/// A package's potentials, built on first use.
pub(crate) struct CchCache {
    ready: OnceLock<Option<Arc<CchPotentials>>>,
    /// Whether the topology keeps its customization arrays
    /// ([`CchTopology::keep_customization_arrays`]).
    keep_customization: bool,
}

impl Default for CchCache {
    fn default() -> Self {
        Self::new(true)
    }
}

impl CchCache {
    /// A cache whose topology keeps its customization arrays or not
    /// (`keep_customization`).
    pub(crate) fn new(keep_customization: bool) -> Self {
        Self {
            ready: OnceLock::new(),
            keep_customization,
        }
    }

    /// The potentials if they have been built (never builds them).
    pub(crate) fn built(&self) -> Option<&Arc<CchPotentials>> {
        self.ready.get().and_then(Option::as_ref)
    }

    /// Builds the topology on the first call, unless the package stores
    /// search arcs; later calls return it. Each stored column's metric is
    /// customized on first use ([`CchPotentials::stored_metric`]).
    pub(crate) fn prepare(&self, g: &Sections<'_>) -> Option<&Arc<CchPotentials>> {
        self.ready
            .get_or_init(|| {
                build_shared(|| CchPotentials::build(g, self.keep_customization)).map(Arc::new)
            })
            .as_ref()
    }

    /// [`Self::prepare`], with every stored column's metric customized.
    pub(crate) fn prepare_all(&self, g: &Sections<'_>) -> Option<&Arc<CchPotentials>> {
        let potentials = self.prepare(g)?;
        // Columns customize side by side: each one's narrow top keeps few
        // threads busy.
        (0..potentials.stored_column_count())
            .into_par_iter()
            .for_each(|column| {
                potentials.stored_metric(g, column);
            });
        Some(potentials)
    }
}

impl CchPotentials {
    fn build(g: &Sections<'_>, keep_customization: bool) -> Option<Self> {
        let columns = g.edge_cost.len().checked_div(g.edge_count).unwrap_or(0);
        let potentials = Self {
            topology: StoredMetric::default(),
            keep_customization,
            metrics: (0..columns).map(|_| StoredMetric::default()).collect(),
            node_count: g.node_count,
            topology_stats: OnceLock::new(),
            own: Mutex::new(Vec::new()),
            own_builds: Builds::default(),
        };
        if g.cch_search_columns == 0 {
            potentials.topology(g)?;
        }
        Some(potentials)
    }
}

// -------------------------------------------------------------------------
// Topology
// -------------------------------------------------------------------------

impl Deref for CchTopology {
    type Target = CchArcs;

    fn deref(&self) -> &CchArcs {
        &self.arcs
    }
}

/// `g`'s node graph, for the CCH build.
fn cch_graph<'g>(g: &Sections<'g>) -> CchGraph<'g> {
    #[cfg(test)]
    wayfarer_package::cch::use_small_batches();
    CchGraph {
        first_out: g.first_out,
        edge_target: g.edge_target,
        lone_in_edge: g.lone_in_edge,
        lone_in_present: g.lone_in_present,
    }
}

impl CchTopology {
    /// The topology the package stores, read in place; else the one of
    /// `g`'s node graph in its stored order. `None` without a stored order,
    /// or when the arcs outgrow the 31-bit arc ids (far beyond a regional
    /// package).
    ///
    /// A stored topology builds no customization arrays here: only a
    /// customization needs them (a column the package stores no metric
    /// for, or an own metric), and builds them then. Its statistics leave
    /// the elimination-tree height at 0.
    pub(crate) fn build(g: &Sections<'_>) -> Option<(Self, PotentialStats)> {
        let mut stats = PotentialStats {
            node_count: g.node_count,
            ..Default::default()
        };
        let started = crate::clock::Stopwatch::start();
        if !g.cch_first_up.is_empty() {
            // SAFETY: the package checked the arrays at open
            // (`check_stored_arcs`), and outlives its potentials: a
            // `RoutingPackage` holds both, drops its file before its
            // potentials without reading them, and the potentials it hands
            // out borrow it.
            let arcs = unsafe { CchArcs::stored(g.cch_first_up, g.cch_up_head) };
            stats.arc_count = arcs.arc_count();
            stats.topology_ms = started.elapsed_ms();
            let topology = Self {
                arcs,
                customization: Mutex::new(None),
                keep_customization: true,
            };
            return Some((topology, stats));
        }
        let ranks = if g.nodes_by_rank {
            None
        } else {
            Some(g.cch_ranks()?)
        };
        let graph = cch_graph(g);
        let arcs = CchArcs::build(&graph, ranks.as_deref())?;
        drop(ranks);
        stats.arc_count = arcs.arc_count();
        let arrays = CustomizationArrays::build(&graph, &arcs)
            .expect("a built topology has an arc for every edge");
        let topology = Self {
            arcs,
            customization: Mutex::new(None),
            keep_customization: true,
        };
        // Levels count from the leaves, so there are as many as the longest
        // path down the tree has nodes.
        stats.elimination_tree_height = arrays.level_start.len() - 1;
        *topology
            .customization
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(arrays));
        stats.topology_ms = started.elapsed_ms();
        Some((topology, stats))
    }

    /// [`Self::build`] the way it was first written: from the node graph,
    /// with per-node upward lists that a node's parent inherits. Kept to check
    /// that `build` gives the same arrays.
    #[cfg(test)]
    pub(crate) fn build_reference(g: &Sections<'_>) -> Option<(Self, PotentialStats)> {
        let mut stats = PotentialStats {
            node_count: g.node_count,
            ..Default::default()
        };
        let started = crate::clock::Stopwatch::start();
        let graph = wayfarer_package::cch_order::NodeGraph::new(g.first_out, g.edge_target);
        let rank = g.cch_ranks()?;
        if rank.len() != g.node_count || !is_permutation(&rank) {
            return None;
        }
        let mut order = vec![0u32; g.node_count];
        for (node, r) in rank.iter().enumerate() {
            order[*r as usize] = node as u32;
        }
        stats.order_ms = started.elapsed_ms();

        let started = crate::clock::Stopwatch::start();
        let n = g.node_count;
        let mut rank = vec![0u32; n];
        for (r, node) in order.iter().enumerate() {
            rank[*node as usize] = r as u32;
        }
        // Upward neighbour sets with fill.
        let mut up = (0..n).map(|_| Vec::new()).collect::<Vec<Vec<u32>>>();
        for node in 0..n as u32 {
            let rn = rank[node as usize];
            for w in graph.neighbours(node) {
                let rw = rank[*w as usize];
                if rw > rn {
                    up[rn as usize].push(rw);
                }
            }
        }
        drop(graph);
        let mut parent = vec![NO_NODE; n];
        for x in 0..n {
            let mut list = std::mem::take(&mut up[x]);
            list.sort_unstable();
            list.dedup();
            if let Some(&p) = list.first() {
                parent[x] = p;
                let rest = list[1..].to_vec();
                up[p as usize].extend(rest);
            }
            list.shrink_to_fit();
            up[x] = list;
        }
        let mut first_up = Vec::with_capacity(n + 1);
        first_up.push(0u32);
        let mut total = 0u64;
        for list in &up {
            total += list.len() as u64;
            first_up.push(total as u32);
        }
        if total >= u64::from(UP_BIT) {
            return None;
        }
        let mut up_head = Vec::with_capacity(total as usize);
        for list in &mut up {
            up_head.extend_from_slice(list);
            *list = Vec::new();
        }
        drop(up);
        let arcs = up_head.len();
        // Downward lists.
        let mut down_count = vec![0u32; n + 1];
        for head in &up_head {
            down_count[*head as usize] += 1;
        }
        let mut first_down = vec![0u32; n + 1];
        for y in 0..n {
            first_down[y + 1] = first_down[y] + down_count[y];
        }
        let mut fill = first_down.clone();
        let mut down_tail = vec![0u32; arcs];
        let mut down_arc = vec![0u32; arcs];
        for x in 0..n {
            for a in first_up[x]..first_up[x + 1] {
                let y = up_head[a as usize] as usize;
                down_tail[fill[y] as usize] = x as u32;
                down_arc[fill[y] as usize] = a;
                fill[y] += 1;
            }
        }
        // Elimination-tree levels and heights.
        let mut level = vec![0u32; n];
        for x in 0..n {
            let p = parent[x];
            if p != NO_NODE {
                level[p as usize] = level[p as usize].max(level[x] + 1);
            }
        }
        let level_count = level.iter().copied().max().map_or(0, |l| l as usize + 1);
        let mut level_size = vec![0u32; level_count + 1];
        for l in &level {
            level_size[*l as usize] += 1;
        }
        let mut level_start = vec![0u32; level_count + 1];
        for l in 0..level_count {
            level_start[l + 1] = level_start[l] + level_size[l];
        }
        let mut fill = level_start.clone();
        let mut level_order = vec![0u32; n];
        for (x, l) in level.iter().enumerate() {
            let l = *l as usize;
            level_order[fill[l] as usize] = x as u32;
            fill[l] += 1;
        }
        // Package edges → arcs.
        let mut edge_arc = vec![NO_NODE; g.edge_count];
        for u in 0..n {
            for e in g.first_out[u]..g.first_out[u + 1] {
                let v = g.edge_target[e as usize] as usize;
                if v == u {
                    continue;
                }
                let (ru, rv) = (rank[u], rank[v]);
                let (lo, hi) = if ru < rv { (ru, rv) } else { (rv, ru) };
                let list =
                    &up_head[first_up[lo as usize] as usize..first_up[lo as usize + 1] as usize];
                let at = list.binary_search(&hi).expect("every edge has an arc");
                let arc = first_up[lo as usize] + at as u32;
                edge_arc[e as usize] = if ru < rv { arc | UP_BIT } else { arc };
            }
        }
        // Statistics: elimination-tree depth = upward search space size.
        let mut depth = vec![0u32; n];
        for x in (0..n).rev() {
            let p = parent[x];
            depth[x] = if p == NO_NODE {
                1
            } else {
                depth[p as usize] + 1
            };
        }
        stats.elimination_tree_height = depth.iter().copied().max().unwrap_or(0) as usize;
        stats.arc_count = arcs;
        stats.topology_ms = started.elapsed_ms();
        let mut node = vec![0u32; n];
        for (v, r) in rank.iter().enumerate() {
            node[*r as usize] = v as u32;
        }
        let arrays = CustomizationArrays {
            first_down,
            down_tail,
            down_arc,
            level_order,
            level_start,
            edge_arc,
            edge_blocks: source_blocks(&cch_graph(g)),
        };
        let order = if rank.iter().enumerate().all(|(v, r)| v as u32 == *r) {
            wayfarer_package::cch::CchOrder::Identity(n)
        } else {
            wayfarer_package::cch::CchOrder::Permutation { rank, node }
        };
        let arcs = CchArcs {
            order,
            first_up: CchArray::Built(first_up.into_iter().map(u64::from).collect()),
            up_head: CchArray::Built(up_head),
        };
        assert!((0..n).all(|x| arcs.parent(x) == parent[x]));
        let topology = Self {
            arcs,
            customization: Mutex::new(Some(Arc::new(arrays))),
            keep_customization: true,
        };
        Some((topology, stats))
    }

    /// Whether `other` has the same arrays (tests); the customization
    /// arrays of both must be built.
    #[cfg(test)]
    pub(crate) fn same_arrays(&self, other: &Self) -> bool {
        let (ours, theirs) = (self.held_arrays(), other.held_arrays());
        let (Some(a), Some(b)) = (ours, theirs) else {
            return false;
        };
        let n = self.node_count();
        n == other.node_count()
            && (0..n as u32).all(|v| self.order.rank(v) == other.order.rank(v))
            && *self.first_up == *other.first_up
            && *self.up_head == *other.up_head
            && a.first_down == b.first_down
            && a.down_tail == b.down_tail
            && a.down_arc == b.down_arc
            && a.level_order == b.level_order
            && a.level_start == b.level_start
            && a.edge_arc == b.edge_arc
            && a.edge_blocks == b.edge_blocks
    }

    /// Topology arrays in memory, with the customization arrays when they
    /// are held.
    fn heap_bytes(&self) -> usize {
        self.arcs.heap_bytes() + self.held_arrays().map_or(0, |arrays| arrays.heap_bytes())
    }

    /// The customization arrays, if held now.
    pub(crate) fn held_arrays(&self) -> Option<Arc<CustomizationArrays>> {
        self.customization
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether customizations keep their arrays (see [`Self::customization`]);
    /// a topology keeps them unless told otherwise. A topology that does not
    /// still holds the arrays it was built with until its first
    /// customization ends.
    pub(crate) fn keep_customization_arrays(&mut self, keep: bool) {
        self.keep_customization = keep;
    }

    /// The customization arrays, built from `g` when they are not held.
    fn customization_arrays(&self, g: &Sections<'_>) -> Arc<CustomizationArrays> {
        let mut held = self
            .customization
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        held.get_or_insert_with(|| {
            Arc::new(
                CustomizationArrays::build(&cch_graph(g), self)
                    .expect("the topology has an arc for every edge (built, or checked at open)"),
            )
        })
        .clone()
    }

    /// Drops the customization arrays when they are not kept and no
    /// customization holds them but the caller's `arrays`.
    fn release_customization_arrays(&self, arrays: Arc<CustomizationArrays>) {
        if self.keep_customization {
            return;
        }
        let mut held = self
            .customization
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // The topology's and the caller's.
        if Arc::strong_count(&arrays) == 2 {
            *held = None;
        }
    }
}

impl CchTopology {
    /// Customizes `cost` (a column of `g`: one cost per package edge,
    /// infinite = unusable) with the edges' turn floors added; see
    /// [`wayfarer_package::cch::customize`].
    pub(crate) fn customize(self: &Arc<Self>, g: &Sections<'_>, cost: &[f32]) -> CchMetric {
        let (up, down) = self.customize_weights(g, cost);
        let arcs = MetricArcs::Topology {
            topology: self.clone(),
            up: CchArray::Built(up),
            down: CchArray::Built(down),
        };
        CchMetric::new(arcs, true)
    }

    /// [`Self::customize`]'s weights, up and down.
    pub(crate) fn customize_weights(&self, g: &Sections<'_>, cost: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let arrays = self.customization_arrays(g);
        let cost = turn_cost::with_floors(cost, &turn_cost::turn_floors(g));
        let weights = wayfarer_package::cch::customize(&self.arcs, &arrays, &cost);
        self.release_customization_arrays(arrays);
        weights
    }

    /// [`wayfarer_package::cch::customize_sequential`] (tests).
    #[cfg(test)]
    pub(crate) fn customize_sequential(
        &self,
        g: &Sections<'_>,
        cost: &[f32],
    ) -> (Vec<f32>, Vec<f32>) {
        let arrays = self.customization_arrays(g);
        wayfarer_package::cch::customize_sequential(&self.arcs, &arrays, cost)
    }
}

// -------------------------------------------------------------------------
// Potentials
// -------------------------------------------------------------------------

/// Ranks per page of a scratch: small, since a query touches the ranks of
/// a few elimination-tree paths, dense only near the top.
const RANK_PAGE_BITS: u32 = 7;
const RANK_PAGE: usize = 1 << RANK_PAGE_BITS;

/// Pages a scratch keeps its capacity for between queries (4 MB).
const PAGES_KEEP: usize = 1 << 11;

/// Per-direction query scratch: by rank, `B` (infinite unless an ancestor of
/// a target, see the module docs) and the memoised potential (NaN until
/// computed).
///
/// Potential evaluation reads a potential for every upward arc on a node's
/// elimination-tree path, so this is a search's hottest memory. The values
/// lie by rank in pages, which a query allocates as it touches ranks and the
/// next one gives back: most neighbours are runs of ranks, read in order.
/// Page 0 is never written; every rank of an untouched page reads it.
#[derive(Default)]
pub(crate) struct PotentialScratch {
    /// By page of ranks: its page in `b` and `pot`.
    dir: Vec<u32>,
    b: Vec<f64>,
    pot: Vec<f64>,
    /// The pages of ranks this query touched.
    pages: Vec<u32>,
    ancestors: Vec<u32>,
    path: Vec<u32>,
    /// On search arcs, the nodes a potential is being computed for (see
    /// [`pot_on_search_arcs`]).
    open: Vec<(u32, u32, f64)>,
    /// What the values were computed for, if anything: they depend only on
    /// it, so a potential for the same key keeps them (matrix cells that
    /// share an endpoint).
    key: Option<MemoKey>,
}

/// A potential's metric (by id), direction and targets, with their initial
/// distances' bits.
#[derive(PartialEq)]
struct MemoKey {
    metric: u64,
    reversed: bool,
    targets: Vec<(u32, u64)>,
}

impl PotentialScratch {
    /// Bytes held for the pages queries touched.
    pub(crate) fn page_bytes(&self) -> usize {
        (self.b.capacity() + self.pot.capacity()) * size_of::<f64>()
    }

    /// Frees the pages (and with them the memo).
    pub(crate) fn release(&mut self) {
        self.clear();
        self.b = Vec::new();
        self.pot = Vec::new();
    }

    /// Bytes the scratch holds between queries: its directory, pages and
    /// walks.
    #[cfg(feature = "experimental-regions")]
    pub(crate) fn held_bytes(&self) -> usize {
        self.page_bytes()
            + (self.dir.capacity()
                + self.pages.capacity()
                + self.ancestors.capacity()
                + self.path.capacity())
                * size_of::<u32>()
            + self.open.capacity() * size_of::<(u32, u32, f64)>()
    }

    /// Frees all [`Self::held_bytes`] (and the memo): the next query
    /// allocates what it touches again.
    #[cfg(feature = "experimental-regions")]
    pub(crate) fn free(&mut self) {
        *self = Self::default();
    }

    /// Forgets every value and the memo.
    fn clear(&mut self) {
        self.key = None;
        for page in self.pages.drain(..) {
            self.dir[page as usize] = 0;
        }
        self.b.truncate(RANK_PAGE);
        self.pot.truncate(RANK_PAGE);
        self.ancestors.clear();
    }

    fn begin(&mut self, n: usize) {
        self.clear();
        if self.b.capacity() > PAGES_KEEP * RANK_PAGE {
            self.b = Vec::new();
            self.pot = Vec::new();
        }
        self.b.resize(RANK_PAGE, f64::INFINITY);
        self.pot.resize(RANK_PAGE, f64::NAN);
        let pages = n.div_ceil(RANK_PAGE);
        if self.dir.len() < pages {
            self.dir.resize(pages, 0);
        }
    }

    /// Where `rank`'s values are, to read.
    #[inline]
    fn at(&self, rank: u32) -> usize {
        ((self.dir[(rank >> RANK_PAGE_BITS) as usize] as usize) << RANK_PAGE_BITS)
            | (rank as usize & (RANK_PAGE - 1))
    }

    /// Where `rank`'s values are, to write: allocates its page.
    #[inline]
    fn at_mut(&mut self, rank: u32) -> usize {
        let page = (rank >> RANK_PAGE_BITS) as usize;
        if self.dir[page] == 0 {
            self.allocate(page);
        }
        self.at(rank)
    }

    #[cold]
    fn allocate(&mut self, page: usize) {
        let len = self.b.len();
        self.dir[page] = (len >> RANK_PAGE_BITS) as u32;
        self.pages.push(page as u32);
        self.b.resize(len + RANK_PAGE, f64::INFINITY);
        self.pot.resize(len + RANK_PAGE, f64::NAN);
    }

    /// Sets `B` at the targets, and lists their ancestors in rank order, by
    /// the elimination tree's `parent`.
    fn seed(&mut self, targets: impl Iterator<Item = (u32, f64)>, parent: impl Fn(u32) -> u32) {
        // An ancestor is marked by an infinite potential (NaN before).
        for (rank, initial) in targets {
            let at = self.at_mut(rank);
            self.b[at] = self.b[at].min(initial);
            let mut x = rank;
            while x != NO_NODE {
                let at = self.at_mut(x);
                if !self.pot[at].is_nan() {
                    break;
                }
                self.pot[at] = f64::INFINITY;
                self.ancestors.push(x);
                x = parent(x);
            }
        }
        for i in 0..self.ancestors.len() {
            let at = self.at(self.ancestors[i]);
            self.pot[at] = f64::NAN;
        }
        self.ancestors.sort_unstable();
    }

    /// Lowers `B` at the upward neighbours `heads` of a node to `bx`, the
    /// node's own, plus their arcs' `weights`.
    #[inline]
    fn push(&mut self, bx: f64, heads: &[u32], weights: &[f32]) {
        for (y, w) in heads.iter().zip(weights) {
            let at = self.at(*y);
            let value = bx + f64::from(*w);
            if value < self.b[at] {
                self.b[at] = value;
            }
        }
    }

    /// The nodes of `rank`'s elimination-tree path without a potential yet,
    /// from `rank` up, into `path`.
    #[inline]
    fn open_path(&mut self, rank: u32, mut parent: impl FnMut(u32) -> u32) {
        self.path.clear();
        let mut x = rank;
        while x != NO_NODE && self.pot[self.at(x)].is_nan() {
            self.path.push(x);
            x = parent(x);
        }
    }

    /// The least of `best` and the potentials at `heads` plus their arcs'
    /// `weights`.
    #[inline]
    fn pull(&self, best: f64, heads: &[u32], weights: &[f32]) -> f64 {
        let least = |a: f64, b: f64| if b < a { b } else { a };
        let value = |y: u32, w: f32| f64::from(w) + self.pot[self.at(y)];
        let mut lanes = [best; 4];
        let ((heads4, heads), (weights4, weights)) =
            (heads.as_chunks::<4>(), weights.as_chunks::<4>());
        for (y, w) in heads.iter().zip(weights) {
            lanes[0] = least(lanes[0], value(*y, *w));
        }
        for (y, w) in heads4.iter().zip(weights4) {
            for lane in 0..4 {
                lanes[lane] = least(lanes[lane], value(y[lane], w[lane]));
            }
        }
        least(least(lanes[0], lanes[1]), least(lanes[2], lanes[3]))
    }
}

/// The CCH potential towards a set of targets (`reversed`: from a set of
/// sources), times `factor`.
pub(crate) struct CchPotential<'a> {
    metric: &'a CchMetric,
    reversed: bool,
    factor: f64,
    scratch: &'a RefCell<PotentialScratch>,
}

impl<'a> CchPotential<'a> {
    /// `targets` are (node, initial distance) pairs; `factor` scales the
    /// column metric to the query's (≤ 1).
    pub(crate) fn new(
        metric: &'a CchMetric,
        targets: &[(u32, f64)],
        reversed: bool,
        factor: f64,
        scratch: &'a RefCell<PotentialScratch>,
    ) -> Self {
        let potential = Self {
            metric,
            reversed,
            factor: factor * POTENTIAL_MARGIN,
            scratch,
        };
        let key = MemoKey {
            metric: metric.id,
            reversed,
            targets: targets
                .iter()
                .map(|(node, initial)| (*node, initial.to_bits()))
                .collect(),
        };
        // The same potential as the scratch's last one (the factor only
        // scales what `get` returns): its memo still holds.
        if scratch.borrow().key.as_ref() != Some(&key) {
            potential.init(targets);
            scratch.borrow_mut().key = Some(key);
        }
        potential
    }

    fn init(&self, targets: &[(u32, f64)]) {
        let s = &mut *self.scratch.borrow_mut();
        s.begin(self.metric.node_count());
        match &self.metric.arcs {
            MetricArcs::Topology { topology, up, down } => {
                init_on_topology(s, topology, if self.reversed { up } else { down }, targets);
            }
            MetricArcs::Search(arcs) => init_on_search_arcs(s, arcs, !self.reversed, targets),
        }
    }

    /// Asks for what [`Self::new`] reads for targets whose ancestors are in
    /// `ancestors` ([`CchPotentials::stored_ancestors`]).
    #[cfg(feature = "experimental-regions")]
    pub(crate) fn read_ahead_new(
        metric: &CchMetric,
        reversed: bool,
        ancestors: &[AncestorRun],
        ahead: &ReadAhead<'_>,
    ) {
        for run in ancestors {
            let arcs = run.arcs[0] as usize..run.arcs[1] as usize;
            match &metric.arcs {
                MetricArcs::Topology { topology, up, down } => {
                    let [first, end] = run.ranks.map(|rank| rank as usize);
                    let toward = if reversed { up } else { down };
                    ahead.range(topology.first_up.get(first..end + 1).unwrap_or(&[]));
                    ahead.range(topology.up_head.get(arcs.clone()).unwrap_or(&[]));
                    ahead.range(toward.get(arcs).unwrap_or(&[]));
                }
                MetricArcs::Search(search) => {
                    ahead.range(search.index_of(run.ranks[0]..run.ranks[1]));
                    ahead.range(search.words_at(arcs));
                }
            }
        }
    }

    /// [`Self::get`], asking for each part it reads just before, in three of
    /// `ahead`'s streams. What a node's arcs lead to is only known once they
    /// are read, so a chain of new nodes still waits for each.
    #[cfg(feature = "experimental-regions")]
    pub(crate) fn get_ahead(&self, node: u32, ahead: &mut ReadAhead<'_>) -> f64 {
        let s = &mut *self.scratch.borrow_mut();
        let r = self.metric.rank(node);
        if s.pot[s.at(r)].is_nan() {
            match &self.metric.arcs {
                MetricArcs::Topology { topology, up, down } => {
                    let away = if self.reversed { down } else { up };
                    s.open_path(r, |x| {
                        let at = x as usize;
                        ahead.blocks(0, &topology.first_up[at..at + 2]);
                        let arcs = topology.up(at);
                        ahead.blocks(1, &away[arcs.clone()]);
                        ahead.blocks(2, &topology.up_head[arcs]);
                        topology.parent(at)
                    });
                    pot_on_topology(s, topology, away, r);
                }
                MetricArcs::Search(arcs) => {
                    pot_on_search_arcs(s, arcs, self.reversed, r, |x| {
                        ahead.blocks(0, arcs.index_of(x..x + 1));
                        ahead.blocks(1, arcs.words_at(arcs.block_of(x)));
                    });
                }
            }
        }
        self.scaled(s.pot[s.at(r)])
    }

    /// The potential towards `targets` (at 0) and `seeds` (node, offset in
    /// request costs): `min(pot(v), min over seeds of d(v, u) + offset)`.
    pub(crate) fn with_offsets(
        metric: &'a CchMetric,
        targets: &[u32],
        seeds: &[(u32, f64)],
        reversed: bool,
        factor: f64,
        scratch: &'a RefCell<PotentialScratch>,
    ) -> Self {
        let scale = factor * POTENTIAL_MARGIN;
        let all =
            targets
                .iter()
                .map(|node| (*node, 0.0))
                .chain(seeds.iter().filter(|(_, offset)| offset.is_finite()).map(
                    |(node, offset)| {
                        let offset = offset / scale;
                        (*node, offset - offset.abs() * 1e-12)
                    },
                ))
                .collect::<Vec<_>>();
        Self::new(metric, &all, reversed, factor, scratch)
    }

    /// The potential at package node `node` (infinite: no target reachable).
    #[inline]
    pub(crate) fn get(&self, node: u32) -> f64 {
        let r = self.metric.rank(node);
        let s = &mut *self.scratch.borrow_mut();
        let mut value = s.pot[s.at(r)];
        if value.is_nan() {
            value = match &self.metric.arcs {
                MetricArcs::Topology { topology, up, down } => {
                    pot_on_topology(s, topology, if self.reversed { down } else { up }, r)
                }
                MetricArcs::Search(arcs) => pot_on_search_arcs(s, arcs, self.reversed, r, |_| {}),
            };
        }
        self.scaled(value)
    }

    /// The potential of an unscaled distance.
    #[inline]
    fn scaled(&self, value: f64) -> f64 {
        if value < f64::INFINITY {
            value * self.factor
        } else {
            f64::INFINITY
        }
    }

    /// The unscaled distance (the exactness check).
    #[cfg(test)]
    pub(crate) fn distance(&self, node: u32) -> f64 {
        let value = self.get(node);
        if value < f64::INFINITY {
            value / self.factor
        } else {
            value
        }
    }
}

/// `B` at the targets' ancestors ([`CchPotential`]) on every arc of a
/// topology, with `toward` the weights towards the targets.
fn init_on_topology(
    s: &mut PotentialScratch,
    t: &CchTopology,
    toward: &[f32],
    targets: &[(u32, f64)],
) {
    s.seed(
        targets
            .iter()
            .map(|(node, initial)| (t.order.rank(*node), *initial)),
        |x| t.parent(x as usize),
    );
    // B(y) = min over downward arcs (y, x) of w(y -> x) + B(x) (forward;
    // reversed: w(x -> y)).
    for i in 0..s.ancestors.len() {
        let x = s.ancestors[i];
        let bx = s.b[s.at(x)];
        if bx.is_finite() {
            let arcs = t.up(x as usize);
            s.push(bx, &t.up_head[arcs.clone()], &toward[arcs]);
        }
    }
}

/// The potential at rank `r` ([`CchPotential`]) and at its ancestors not
/// memoised yet, on every arc of a topology, with `away` the weights away
/// from `r`.
fn pot_on_topology(s: &mut PotentialScratch, t: &CchTopology, away: &[f32], r: u32) -> f64 {
    s.open_path(r, |x| t.parent(x as usize));
    // pot(v) = min(B(v), min over upward arcs (v, y) of
    // w(v -> y) + pot(y)) (forward; reversed: w(y -> v)). Every
    // upward neighbour is an ancestor, memoised by now.
    let mut value = f64::INFINITY;
    for i in (0..s.path.len()).rev() {
        let x = s.path[i];
        let at = s.at_mut(x);
        let arcs = t.up(x as usize);
        value = s.pull(s.b[at], &t.up_head[arcs.clone()], &away[arcs]);
        s.pot[at] = value;
    }
    value
}

/// [`init_on_topology`] on search arcs, `down` the direction towards the
/// targets: `B` at every node their arcs lead up to.
fn init_on_search_arcs(
    s: &mut PotentialScratch,
    arcs: &SearchArcs<'_>,
    down: bool,
    targets: &[(u32, f64)],
) {
    // The nodes with a `B` not followed yet, the lowest rank first (a heap
    // of the ranks' complements): every arc into a node is seen before it.
    let mut found = std::collections::BinaryHeap::from(std::mem::take(&mut s.ancestors));
    let lower = |s: &mut PotentialScratch, node: u32, value: f64| {
        let at = s.at_mut(node);
        let before = s.b[at];
        if value < before {
            s.b[at] = value;
            if before == f64::INFINITY {
                return true;
            }
        }
        false
    };
    for (node, initial) in targets {
        if lower(s, *node, *initial) {
            found.push(!*node);
        }
    }
    while let Some(x) = found.pop() {
        let bx = s.b[s.at(!x)];
        arcs.for_each(!x, down, |y, w| {
            if lower(s, y, bx + f64::from(w)) {
                found.push(!y);
            }
        });
    }
    s.ancestors = found.into_vec();
}

/// [`pot_on_topology`] on search arcs, `down` the direction away from `r`:
/// at every node its arcs lead up to, depth first, each arc followed once.
/// Calls `before` with each of these nodes before its arcs are read.
#[inline(always)]
fn pot_on_search_arcs(
    s: &mut PotentialScratch,
    arcs: &SearchArcs<'_>,
    down: bool,
    r: u32,
    mut before: impl FnMut(u32),
) -> f64 {
    // The nodes on the way to the one being done: the node, its next arc,
    // and the least cost over the arcs before that.
    s.open.clear();
    let mut node = r;
    let (mut next, mut best) = (0, s.b[s.at(r)]);
    before(r);
    loop {
        let mut above = None;
        let stopped = arcs.walk_from(node, down, next, |y, w| {
            if w == f32::INFINITY {
                return true;
            }
            let pot = s.pot[s.at(y)];
            if pot.is_nan() {
                above = Some(y);
                return false;
            }
            let value = f64::from(w) + pot;
            if value < best {
                best = value;
            }
            true
        });
        if let (Some(arc), Some(y)) = (stopped, above) {
            before(y);
            s.open.push((node, arc, best));
            (node, next, best) = (y, 0, s.b[s.at(y)]);
            continue;
        }
        let at = s.at_mut(node);
        s.pot[at] = best;
        let Some((below, arc, least)) = s.open.pop() else {
            return best;
        };
        (node, next, best) = (below, arc, least);
    }
}

/// The blocks of every node that `arcs` lead up to from `nodes`, either way,
/// as runs (see [`CchPotentials::stored_ancestors`]).
#[cfg(feature = "experimental-regions")]
fn search_ancestor_runs(
    arcs: &SearchArcs<'_>,
    nodes: &[u32],
    gap: u32,
) -> Option<Vec<AncestorRun>> {
    use wayfarer_package::search_arcs::BLOCK_NODES;

    let mut seen = nodes.iter().copied().collect::<rustc_hash::FxHashSet<_>>();
    let mut open = seen.iter().copied().collect::<Vec<_>>();
    while let Some(node) = open.pop() {
        arcs.for_each_both(node, |head, _, _| {
            if seen.insert(head) {
                open.push(head);
            }
        });
    }
    let size = BLOCK_NODES as u32;
    let blocks = seen
        .into_iter()
        .map(|node| node / size)
        .collect::<rustc_hash::FxHashSet<_>>();
    joined_runs(
        blocks
            .into_iter()
            .map(|block| {
                let first = block * size;
                ([first, first + size], arcs.block_of(first))
            })
            .collect(),
        gap,
    )
}

/// Runs of ranks with where their arcs lie, ascending, joined where at most
/// `gap` lies between two; `None` for arcs beyond what a run can name.
#[cfg(feature = "experimental-regions")]
fn joined_runs(
    mut parts: Vec<([u32; 2], std::ops::Range<usize>)>,
    gap: u32,
) -> Option<Vec<AncestorRun>> {
    parts.sort_unstable_by_key(|(ranks, _)| *ranks);
    let mut runs = Vec::<AncestorRun>::new();
    for (ranks, arcs) in parts {
        let arcs = [
            u32::try_from(arcs.start).ok()?,
            u32::try_from(arcs.end).ok()?,
        ];
        match runs.last_mut() {
            Some(run) if arcs[0] - run.arcs[1] <= gap => {
                run.ranks[1] = ranks[1];
                run.arcs[1] = arcs[1];
            }
            _ => runs.push(AncestorRun { ranks, arcs }),
        }
    }
    Some(runs)
}

/// Rounds of gate offsets (see [`GatedPotential`]).
const GATE_ROUNDS: usize = 6;
/// Distinct gate nodes up to which gate offsets are solved exactly.
pub(crate) const EXACT_GATE_NODES: usize = 256;

/// An f64 ordered by `total_cmp`, for heaps.
#[derive(Clone, Copy, PartialEq)]
struct OrderedCost(f64);
impl Eq for OrderedCost {}
impl PartialOrd for OrderedCost {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for OrderedCost {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// A gate of a [`GatedPotential`] on one side: the node a path reaches it at
/// (forward: the edge's source; backward: its target), the node it continues
/// from (the other end), and the request cost of the edge.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PotentialGate {
    pub node: u32,
    pub end: u32,
    pub cost: f64,
}

/// CCH potentials for a request with discount gates (edges it makes cheaper
/// than the stored metric bounds, or usable where it is not; see
/// `search::gates`).
///
/// A path to the targets either uses no gate, and costs at least `pot(v)`,
/// or reaches a first gate `e` at its node `u` through edges the metric
/// bounds. So `pi(v) = min(pot(v), min over gates of d(v, u) + off(e))` with
/// `off(e) = c(e) + pi'(w)`, for any consistent lower bound `pi'` on the
/// request's costs from `w`, is a lower bound. That is one elimination-tree
/// query with the gates' nodes as further targets at their offsets.
///
/// With at most [`EXACT_GATE_NODES`] gate nodes the offsets are exact:
/// `off(e) = c(e) + min(pot(w), min over gates g of d(w, u_g) + off(g))`,
/// a Dijkstra over the gates with CCH distances between their ends and
/// nodes (see [`exact_offsets`]). Beyond that the offsets start from `pi' = floor * pot` (or 0) and are raised in rounds
/// with the previous round's `pi`. Within a round, gates that continue
/// straight into another gate (its node is this one's end: a discounted
/// corridor, both directions of an opened way) take `off(e) = min(c(e) +
/// pi'(w), c(e) + off(g))` by a Dijkstra over the gates, so chains settle at
/// once. Each round is a valid lower bound at least as high as the one
/// before, so every gate edge keeps `pi(u) <= c(e) + pi(w)` and the bound
/// stays consistent. With every gate an edge the
/// metric bounds, each edge costs at least `floor` times its metric cost,
/// and `floor * pot` is a consistent lower bound too: the larger of the two
/// is used.
pub(crate) struct GatedPotential<'a> {
    base: CchPotential<'a>,
    gated: Option<CchPotential<'a>>,
    floor: f64,
}

impl<'a> GatedPotential<'a> {
    pub(crate) fn new(
        metric: &'a CchMetric,
        targets: &[(u32, f64)],
        reversed: bool,
        factor: f64,
        gates: &[PotentialGate],
        floor: f64,
        scratch: &'a RefCell<PotentialScratch>,
        gated_scratch: &'a RefCell<PotentialScratch>,
    ) -> Self {
        // Target offsets in request costs; seeds in metric units (`get`
        // scales them back), lowered by a hair against rounding.
        let scale = factor * POTENTIAL_MARGIN;
        let seeds = targets
            .iter()
            .filter(|(_, offset)| offset.is_finite())
            .map(|(node, offset)| {
                let offset = if *offset > 0.0 {
                    offset / scale * (1.0 - 1e-12)
                } else {
                    0.0
                };
                (*node, offset)
            })
            .collect::<Vec<_>>();
        let base = CchPotential::new(metric, &seeds, reversed, factor, scratch);
        if gates.is_empty() {
            return Self {
                base,
                gated: None,
                floor: 0.0,
            };
        }
        // Gate offsets are scaled as the targets' are.
        // Gates by the node they continue from (`end`), to relax the gates
        // ending where a settled gate starts.
        let mut by_end = FxHashMap::<u32, Vec<usize>>::default();
        for (index, gate) in gates.iter().enumerate() {
            by_end.entry(gate.end).or_default().push(index);
        }
        let chained = |mut offsets: Vec<f64>| {
            use std::cmp::Reverse;
            let mut heap = std::collections::BinaryHeap::new();
            for (index, offset) in offsets.iter().enumerate() {
                if offset.is_finite() {
                    heap.push((Reverse(OrderedCost(*offset)), index));
                }
            }
            while let Some((Reverse(OrderedCost(offset)), index)) = heap.pop() {
                if offset > offsets[index] {
                    continue;
                }
                for &other in by_end.get(&gates[index].node).into_iter().flatten() {
                    let value = gates[other].cost + offset;
                    if value < offsets[other] {
                        offsets[other] = value;
                        heap.push((Reverse(OrderedCost(value)), other));
                    }
                }
            }
            offsets
        };
        let build = |offsets: &[f64]| {
            let mut all = seeds.clone();
            all.extend(
                gates
                    .iter()
                    .zip(offsets)
                    .filter(|(_, offset)| offset.is_finite())
                    .map(|(gate, offset)| (gate.node, offset / scale * (1.0 - 1e-12))),
            );
            CchPotential::new(metric, &all, reversed, factor, gated_scratch)
        };
        if let Some(offsets) = exact_offsets(metric, reversed, scale, gates, |node| base.get(node))
        {
            let potential = Self {
                gated: Some(build(&offsets)),
                base,
                floor,
            };
            return potential;
        }
        let mut offsets = chained(
            gates
                .iter()
                .map(|gate| {
                    let lower = if floor > 0.0 {
                        floor * base.get(gate.end)
                    } else {
                        0.0
                    };
                    gate.cost + lower
                })
                .collect(),
        );
        let mut potential = Self {
            gated: Some(build(&offsets)),
            base,
            floor,
        };
        for _ in 1..GATE_ROUNDS {
            let raised = chained(
                gates
                    .iter()
                    .map(|gate| gate.cost + potential.get(gate.end))
                    .collect(),
            );
            let higher = raised
                .iter()
                .zip(&offsets)
                .any(|(new, old)| *new > *old + 1e-9 * old.abs().max(1.0));
            if !higher {
                break;
            }
            offsets = raised;
            potential.gated = Some(build(&offsets));
        }
        potential
    }

    /// The lower bound at `node` (infinite: no target is reachable).
    #[inline]
    pub(crate) fn get(&self, node: u32) -> f64 {
        let Some(gated) = &self.gated else {
            return self.base.get(node);
        };
        let value = gated.get(node);
        if self.floor > 0.0 {
            value.max(self.floor * self.base.get(node))
        } else {
            value
        }
    }
}

/// CCH distances from any node to each of a set of gate nodes (forward;
/// `reversed`: from each gate node to any node), in metric units.
///
/// An up-down shortest path meets at a common elimination-tree ancestor `z`,
/// so `d(w, u) = min over z of up(w, z) + down(z, u)`. Each gate node's
/// search up its ancestors is bucketed at every ancestor; a query searches up
/// from its node and scans the buckets it meets.
pub(crate) struct GateDistances<'a> {
    metric: &'a CchMetric,
    reversed: bool,
    buckets: FxHashMap<u32, Vec<(usize, f64)>>,
    count: usize,
}

impl<'a> GateDistances<'a> {
    pub(crate) fn new(metric: &'a CchMetric, reversed: bool, gate_nodes: &[u32]) -> Self {
        // Forward: up(w, z) leaves `w` along arcs low → high (`up`), and
        // down(z, u) reaches `u` along arcs high → low (`down`), searched
        // from `u` upwards. Backward the other way round.
        let mut buckets = FxHashMap::<u32, Vec<(usize, f64)>>::default();
        let mut space = Vec::new();
        for (index, node) in gate_nodes.iter().enumerate() {
            metric.search_up(*node, !reversed, &mut space);
            for (z, d) in &space {
                if d.is_finite() {
                    buckets.entry(*z).or_default().push((index, *d));
                }
            }
        }
        Self {
            metric,
            reversed,
            buckets,
            count: gate_nodes.len(),
        }
    }

    /// Distances from `node` to every gate node (`reversed`: from them).
    pub(crate) fn from(&self, node: u32) -> Vec<f64> {
        let mut distance = vec![f64::INFINITY; self.count];
        let mut space = Vec::new();
        self.metric.search_up(node, self.reversed, &mut space);
        for (z, d) in &space {
            if !d.is_finite() {
                continue;
            }
            for (index, down) in self.buckets.get(z).into_iter().flatten() {
                let value = d + down;
                if value < distance[*index] {
                    distance[*index] = value;
                }
            }
        }
        distance
    }
}

/// Elimination-tree search from `node` up its ancestors (in rank order):
/// (ancestor rank, distance) into `out`, with `weights[a]` the cost of arc
/// `a` in the direction searched.
fn elimination_search(t: &CchTopology, node: u32, weights: &[f32], out: &mut Vec<(u32, f64)>) {
    out.clear();
    let mut x = t.order.rank(node);
    while x != NO_NODE {
        out.push((x, f64::INFINITY));
        x = t.parent(x as usize);
    }
    out[0].1 = 0.0;
    // Every upward arc of a node on the path leads to a later node on it.
    for i in 0..out.len() {
        let (x, dx) = out[i];
        if !dx.is_finite() {
            continue;
        }
        let arcs = t.first_up[x as usize] as usize..t.first_up[x as usize + 1] as usize;
        let mut j = i + 1;
        for (y, w) in t.up_head[arcs.clone()].iter().zip(&weights[arcs]) {
            while out[j].0 < *y {
                j += 1;
            }
            let value = dx + f64::from(*w);
            if value < out[j].1 {
                out[j].1 = value;
            }
        }
    }
}

/// Exact gate offsets (see [`GatedPotential`]), or `None` with more than
/// [`EXACT_GATE_NODES`] distinct gate nodes or ends.
///
/// `d(w, u)` between every gate end `w` and gate node `u` comes from their
/// elimination-tree searches: an up-down shortest path meets at a common
/// ancestor `z`, so `d(w, u) = min over z of up(w, z) + down(z, u)`, with the
/// nodes' searches bucketed at each ancestor. Forward, `up` follows arcs
/// away from `w` and `down` arcs into `u`; backward (paths from the origins,
/// so from `u` to `w`) the other way round. The offsets then settle in
/// increasing order, each gate relaxing the gates whose end reaches it.
fn exact_offsets(
    metric: &CchMetric,
    reversed: bool,
    scale: f64,
    gates: &[PotentialGate],
    base: impl Fn(u32) -> f64,
) -> Option<Vec<f64>> {
    // (the distances come from `GateDistances`)
    let mut nodes = gates.iter().map(|gate| gate.node).collect::<Vec<_>>();
    nodes.sort_unstable();
    nodes.dedup();
    let mut ends = gates.iter().map(|gate| gate.end).collect::<Vec<_>>();
    ends.sort_unstable();
    ends.dedup();
    if nodes.len() > EXACT_GATE_NODES || ends.len() > EXACT_GATE_NODES {
        return None;
    }
    let distances = GateDistances::new(metric, reversed, &nodes);
    // distance[end][node], in metric units.
    let distance = ends
        .iter()
        .map(|end| distances.from(*end))
        .collect::<Vec<_>>();
    let end_row = |node: u32| ends.binary_search(&node).ok();
    let node_column = |node: u32| nodes.binary_search(&node).ok();
    let mut offsets = gates
        .iter()
        .map(|gate| gate.cost + base(gate.end))
        .collect::<Vec<_>>();
    let mut settled = vec![false; gates.len()];
    while let Some(next) = (0..gates.len())
        .filter(|index| !settled[*index] && offsets[*index].is_finite())
        .min_by(|a, b| offsets[*a].total_cmp(&offsets[*b]).then(a.cmp(b)))
    {
        settled[next] = true;
        let column = node_column(gates[next].node)?;
        for (index, gate) in gates.iter().enumerate() {
            if settled[index] {
                continue;
            }
            let row = end_row(gate.end)?;
            let value = gate.cost + scale * distance[row][column] + offsets[next];
            if value < offsets[index] {
                offsets[index] = value;
            }
        }
    }
    Some(offsets)
}

// -------------------------------------------------------------------------
// Read-only accessors for the regions prototype (`crate::regions`)
// -------------------------------------------------------------------------

#[cfg(feature = "experimental-regions")]
impl CchTopology {
    /// Nodes in the order.
    pub(crate) fn node_count(&self) -> usize {
        self.arcs.node_count()
    }

    /// The package node at rank `rank`.
    pub(crate) fn node_at(&self, rank: u32) -> u32 {
        self.order.node(rank)
    }

    /// `nodes` and all their ancestors as runs of ranks with their arcs.
    #[cfg(feature = "experimental-regions")]
    fn ancestor_runs(&self, nodes: &[u32], gap: u32) -> Option<Vec<AncestorRun>> {
        let mut seen = rustc_hash::FxHashSet::default();
        for node in nodes {
            let mut x = self.order.rank(*node);
            while x != NO_NODE && seen.insert(x) {
                x = self.parent(x as usize);
            }
        }
        joined_runs(
            seen.into_iter()
                .map(|x| ([x, x + 1], self.up(x as usize)))
                .collect(),
            gap,
        )
    }

    /// The elimination-tree parent of rank `rank` (`None` at a root). Nodes
    /// in different subtrees of one node share no edge: every edge joins a
    /// node to one of its ancestors.
    pub(crate) fn parent_of(&self, rank: u32) -> Option<u32> {
        let parent = self.parent(rank as usize);
        (parent != NO_NODE).then_some(parent)
    }
}

// -------------------------------------------------------------------------
// One-to-all distances and via candidates (alternatives)
// -------------------------------------------------------------------------

impl CchMetric {
    /// Node-level distances from `source` to every node and from every node
    /// to `target`, by rank, in metric units, as `[from, to]` pairs (PHAST:
    /// the search up from each, then one sweep down the ranks for both
    /// trees, which reads every arc once).
    pub(crate) fn both_to_all(&self, source: u32, target: u32) -> Vec<[f32; 2]> {
        let mut distance = vec![[f32::INFINITY; 2]; self.node_count()];
        let mut space = Vec::new();
        // Forward: up the tree along arcs low → high (`up`), then down along
        // high → low (`down`). Backward the other way round.
        self.search_up(source, false, &mut space);
        for (x, d) in &space {
            distance[*x as usize][0] = *d as f32;
        }
        self.search_up(target, true, &mut space);
        for (x, d) in &space {
            distance[*x as usize][1] = *d as f32;
        }
        match &self.arcs {
            MetricArcs::Topology { topology, up, down } => {
                sweep_down(&mut distance, |x, relax| {
                    let arcs = topology.up(x);
                    for ((y, up), down) in topology.up_head[arcs.clone()]
                        .iter()
                        .zip(&up[arcs.clone()])
                        .zip(&down[arcs])
                    {
                        relax(*y, *up, *down);
                    }
                });
            }
            MetricArcs::Search(arcs) => {
                sweep_down(&mut distance, |x, relax| {
                    arcs.for_each_both(x as u32, relax)
                });
            }
        }
        distance
    }
}

/// The sweep of [`CchMetric::both_to_all`] down the ranks, in memory order:
/// every upward neighbour has a higher rank. `arcs` calls its second
/// argument with each upward arc of a rank: (head, up weight, down weight).
#[inline(always)]
fn sweep_down(distance: &mut [[f32; 2]], arcs: impl Fn(usize, &mut dyn FnMut(u32, f32, f32))) {
    for x in (0..distance.len()).rev() {
        let [mut from, mut to] = distance[x];
        arcs(x, &mut |y, up, down| {
            let [from_y, to_y] = distance[y as usize];
            let value = from_y + down;
            if value < from {
                from = value;
            }
            let value = to_y + up;
            if value < to {
                to = value;
            }
        });
        distance[x] = [from, to];
    }
}

/// Single-edge via candidates after the plateaus (see [`via_plateaus`]).
const VIA_FALLBACK_EDGES: usize = 24;

/// Ranks per task of the plateau scan.
const PLATEAU_SCAN_CHUNK: usize = 16_384;

/// A via edge for an alternative route: the middle of a plateau, a stretch
/// of edges on both the shortest-path tree from the origin and the one to
/// the destination (Bader et al.), so that the route through it is locally
/// optimal over the plateau's length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ViaCandidate {
    pub edge: u32,
    /// Node-level cost of the route through the plateau (metric units).
    pub cost: f64,
    /// The plateau's length (metric units).
    pub plateau: f64,
}

/// The two node-level trees of [`via_plateaus`] (by rank: distance from the
/// source, distance to the target) and its cost bound, kept for
/// [`via_singles`].
pub(crate) struct ViaTrees {
    distance: Vec<[f32; 2]>,
    bound: f32,
}

/// Via candidates between nodes `source` and `target` on `metric` (customized
/// from per-edge `costs`), using none of the `excluded` edges, whose route
/// costs at most `max_ratio * D` (`D` the shortest distance): the plateaus
/// at least `min_plateau * D` long, longest first. For short detours a
/// plateau cannot catch (both trees may leave a short branch at its ends),
/// [`via_singles`] lists single edges from the returned trees, which are
/// `None` when the target cannot be reached.
pub(crate) fn via_plateaus(
    g: &Sections<'_>,
    metric: &CchMetric,
    costs: &[f32],
    source: u32,
    target: u32,
    max_ratio: f64,
    min_plateau: f64,
    excluded: &rustc_hash::FxHashSet<u32>,
) -> (Vec<ViaCandidate>, Option<ViaTrees>) {
    let distance = metric.both_to_all(source, target);
    let rank = |v: u32| metric.rank(v) as usize;
    let total = f64::from(distance[rank(target)][0]);
    if !total.is_finite() || total <= 0.0 {
        return (Vec::new(), None);
    }
    let bound = (max_ratio * total) as f32;
    let plateau = plateau_edges(g, metric, costs, &distance, bound);
    let candidates = plateau_chains(metric, &plateau, &distance, total, min_plateau, excluded);
    (candidates, Some(ViaTrees { distance, bound }))
}

/// Plateau edges: (tail, edge, head) on both trees, at most one out of each
/// tail (its first), by the tail's rank.
fn plateau_edges(
    g: &Sections<'_>,
    metric: &CchMetric,
    costs: &[f32],
    distance: &[[f32; 2]],
    bound: f32,
) -> Vec<(u32, u32, u32)> {
    let rank = |v: u32| metric.rank(v) as usize;
    // f32 sums along the sweeps: equal within a few ulps of the distance.
    let tolerance = |value: f32| 1e-5 * value.max(1.0) + 1e-5;
    let inside = |from: f32, to: f32| from + to <= bound;
    let n = g.node_count;
    (0..n.div_ceil(PLATEAU_SCAN_CHUNK))
        .into_par_iter()
        .map(|chunk| {
            let ranks = chunk * PLATEAU_SCAN_CHUNK..((chunk + 1) * PLATEAU_SCAN_CHUNK).min(n);
            let mut found = Vec::new();
            for (ru, [from_u, to_u]) in ranks.clone().zip(&distance[ranks]) {
                if !inside(*from_u, *to_u) {
                    continue;
                }
                let u = metric.node(ru as u32);
                for e in g.first_out[u as usize]..g.first_out[u as usize + 1] {
                    let w = g.edge_target[e as usize];
                    let c = costs[e as usize];
                    if w == u || !c.is_finite() {
                        continue;
                    }
                    let [from_w, to_w] = distance[rank(w)];
                    if !inside(from_w, to_w) {
                        continue;
                    }
                    // A turn floor only adds to the cost: most edges are
                    // off a tree without it.
                    if from_u + c - from_w > tolerance(from_w) || to_w + c - to_u > tolerance(*to_u)
                    {
                        continue;
                    }
                    let c = if metric.floors {
                        turn_cost::add_floor(c, turn_cost::turn_floor(g, e))
                    } else {
                        c
                    };
                    let on_from = (from_u + c - from_w).abs() <= tolerance(from_w);
                    let on_to = (to_w + c - to_u).abs() <= tolerance(*to_u);
                    if on_from && on_to {
                        found.push((u, e, w));
                        break;
                    }
                }
            }
            found
        })
        .collect::<Vec<_>>()
        .concat()
}

/// The plateaus among `plateau`'s edges (chains of them, each started at a
/// tail no plateau edge enters, in `plateau`'s order) at least `min_plateau
/// * total` long and on none of the `excluded` edges, longest first.
fn plateau_chains(
    metric: &CchMetric,
    plateau: &[(u32, u32, u32)],
    distance: &[[f32; 2]],
    total: f64,
    min_plateau: f64,
    excluded: &rustc_hash::FxHashSet<u32>,
) -> Vec<ViaCandidate> {
    let rank = |v: u32| metric.rank(v) as usize;
    let n = metric.node_count();
    // By the tail's rank: its plateau edge's index in `plateau`, plus one
    // (0: none); a tail has at most one.
    let mut next = vec![0u32; n];
    let mut heads = Bits::new(n);
    for (index, (u, _, w)) in plateau.iter().enumerate() {
        next[rank(*u)] = index as u32 + 1;
        heads.insert(rank(*w));
    }
    let from = |r: usize| distance[r][0];
    let mut seen = Bits::new(n);
    let mut candidates = Vec::new();
    let mut chain = Vec::new();
    for (start, _, _) in plateau {
        let rs = rank(*start);
        if heads.contains(rs) || !seen.insert(rs) {
            continue;
        }
        // (edge, rank of its head) along the chain.
        chain.clear();
        let mut last = rs;
        while next[last] != 0 {
            let (_, edge, head) = plateau[next[last] as usize - 1];
            let rh = rank(head);
            chain.push((edge, rh));
            if !seen.insert(rh) {
                break;
            }
            last = rh;
        }
        if chain.iter().any(|(edge, _)| excluded.contains(edge)) {
            continue;
        }
        let length = f64::from(from(last) - from(rs));
        if length < min_plateau * total {
            continue;
        }
        let middle = f64::from(from(rs)) + length / 2.0;
        let edge = chain
            .iter()
            .find(|(_, rh)| f64::from(from(*rh)) >= middle)
            .map_or(chain[0].0, |(edge, _)| *edge);
        candidates.push(ViaCandidate {
            edge,
            cost: f64::from(distance[rs][0] + distance[rs][1]),
            plateau: length,
        });
    }
    candidates.sort_by(|a, b| {
        b.plateau
            .total_cmp(&a.plateau)
            .then(a.cost.total_cmp(&b.cost))
            .then(a.edge.cmp(&b.edge))
    });
    candidates
}

/// A fixed-size bit set.
struct Bits(Vec<u64>);

impl Bits {
    fn new(len: usize) -> Self {
        Self(vec![0; len.div_ceil(64)])
    }

    fn contains(&self, index: usize) -> bool {
        self.0[index >> 6] >> (index & 63) & 1 != 0
    }

    /// Whether `index` was not in the set yet.
    fn insert(&mut self, index: usize) -> bool {
        let fresh = !self.contains(index);
        self.0[index >> 6] |= 1 << (index & 63);
        fresh
    }
}

/// The single-edge via candidates that follow [`via_plateaus`]' plateaus: up
/// to [`VIA_FALLBACK_EDGES`] edges on none of the `excluded` edges, by the
/// cost of the cheapest route through them within the bound (plateau 0),
/// then by edge.
pub(crate) fn via_singles(
    g: &Sections<'_>,
    metric: &CchMetric,
    costs: &[f32],
    trees: &ViaTrees,
    excluded: &rustc_hash::FxHashSet<u32>,
) -> Vec<ViaCandidate> {
    let (distance, bound, rank) = (&trees.distance, trees.bound, |v: u32| {
        metric.rank(v) as usize
    });
    let mut singles = (0..g.node_count)
        .into_par_iter()
        .filter(|r| distance[*r][0] + distance[*r][1] <= bound)
        .flat_map_iter(|ru| {
            let u = metric.node(ru as u32);
            (g.first_out[u as usize]..g.first_out[u as usize + 1]).filter_map(move |e| {
                let w = g.edge_target[e as usize];
                let c = costs[e as usize];
                if w == u || !c.is_finite() || excluded.contains(&e) {
                    return None;
                }
                let cost = distance[ru][0] + c + distance[rank(w)][1];
                (cost <= bound).then_some((cost, e))
            })
        })
        .collect::<Vec<_>>();
    let order = |a: &(f32, u32), b: &(f32, u32)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1));
    let keep = VIA_FALLBACK_EDGES.min(singles.len());
    if keep > 0 && keep < singles.len() {
        singles.select_nth_unstable_by(keep - 1, order);
        singles.truncate(keep);
    }
    singles.sort_unstable_by(order);
    singles
        .into_iter()
        .map(|(cost, edge)| ViaCandidate {
            edge,
            cost: f64::from(cost),
            plateau: 0.0,
        })
        .collect()
}

// The via candidates as they were first computed (two separate sweeps, the
// plateau chains in hash maps, the single edges always listed): the
// reference the tests compare `via_plateaus` and `via_singles` with.

#[cfg(test)]
impl CchMetric {
    /// Node-level distances from `node` to every node (`reversed`: from every
    /// node to `node`), by rank, in metric units (PHAST: the elimination-tree
    /// search up from `node`, then one sweep down the ranks).
    pub(crate) fn one_to_all(&self, node: u32, reversed: bool) -> Vec<f32> {
        let n = self.node_count();
        // Forward: up the tree along arcs low → high (`up`), then down along
        // high → low (`down`). Backward the other way round.
        let mut distance = vec![f32::INFINITY; n];
        let mut space = Vec::new();
        self.search_up(node, reversed, &mut space);
        for (x, d) in &space {
            distance[*x as usize] = *d as f32;
        }
        // Every upward neighbour has a higher rank: one sweep down the
        // ranks, in memory order.
        for x in (0..n).rev() {
            let mut best = distance[x];
            let mut relax = |y: u32, w: f32| {
                let value = distance[y as usize] + w;
                if value < best {
                    best = value;
                }
            };
            match &self.arcs {
                MetricArcs::Topology { topology, up, down } => {
                    let weights = if reversed { up } else { down };
                    for arc in topology.up(x) {
                        relax(topology.up_head[arc], weights[arc]);
                    }
                }
                MetricArcs::Search(arcs) => arcs.for_each(x as u32, !reversed, relax),
            }
            distance[x] = best;
        }
        distance
    }
}

/// The plateaus of [`via_plateaus`] followed by every candidate of
/// [`via_singles`].
#[cfg(test)]
pub(crate) fn via_candidates_reference(
    g: &Sections<'_>,
    metric: &CchMetric,
    costs: &[f32],
    source: u32,
    target: u32,
    max_ratio: f64,
    min_plateau: f64,
    excluded: &rustc_hash::FxHashSet<u32>,
) -> Vec<ViaCandidate> {
    let (from, to) = rayon::join(
        || metric.one_to_all(source, false),
        || metric.one_to_all(target, true),
    );
    let rank = |v: u32| metric.rank(v) as usize;
    let total = f64::from(from[rank(target)]);
    if !total.is_finite() || total <= 0.0 {
        return Vec::new();
    }
    let bound = (max_ratio * total) as f32;
    // f32 sums along the sweeps: equal within a few ulps of the distance.
    let tolerance = |value: f32| 1e-5 * value.max(1.0) + 1e-5;
    let inside = |node: u32| {
        let r = rank(node);
        from[r] + to[r] <= bound
    };
    let floors = if metric.floors {
        turn_cost::turn_floors(g)
    } else {
        vec![0.0; g.edge_count]
    };
    // Plateau edges: (tail, edge, head), on both trees.
    let plateau = (0..g.node_count)
        .into_par_iter()
        .filter(|r| from[*r] + to[*r] <= bound)
        .filter_map(|ru| {
            let u = metric.node(ru as u32);
            (g.first_out[u as usize]..g.first_out[u as usize + 1]).find_map(|e| {
                let w = g.edge_target[e as usize];
                let c = turn_cost::add_floor(costs[e as usize], floors[e as usize]);
                if w == u || !c.is_finite() || !inside(w) {
                    return None;
                }
                let rw = rank(w);
                let on_from = (from[ru] + c - from[rw]).abs() <= tolerance(from[rw]);
                let on_to = (to[rw] + c - to[ru]).abs() <= tolerance(to[ru]);
                (on_from && on_to).then_some((u, e, w))
            })
        })
        .collect::<Vec<_>>();
    let next = plateau
        .iter()
        .map(|(u, e, w)| (*u, (*e, *w)))
        .collect::<FxHashMap<_, _>>();
    let heads = plateau
        .iter()
        .map(|(_, _, w)| *w)
        .collect::<rustc_hash::FxHashSet<_>>();
    let mut candidates = Vec::new();
    let mut seen = rustc_hash::FxHashSet::default();
    for (start, _, _) in &plateau {
        if heads.contains(start) || !seen.insert(*start) {
            continue;
        }
        let mut chain = Vec::new();
        let mut node = *start;
        while let Some((edge, head)) = next.get(&node) {
            chain.push((*edge, *head));
            if !seen.insert(*head) {
                break;
            }
            node = *head;
        }
        if chain.iter().any(|(edge, _)| excluded.contains(edge)) {
            continue;
        }
        let rs = rank(*start);
        let length = f64::from(from[rank(node)] - from[rs]);
        if length < min_plateau * total {
            continue;
        }
        let middle = f64::from(from[rs]) + length / 2.0;
        let edge = chain
            .iter()
            .find(|(_, head)| f64::from(from[rank(*head)]) >= middle)
            .map_or(chain[0].0, |(edge, _)| *edge);
        candidates.push(ViaCandidate {
            edge,
            cost: f64::from(from[rs] + to[rs]),
            plateau: length,
        });
    }
    candidates.sort_by(|a, b| {
        b.plateau
            .total_cmp(&a.plateau)
            .then(a.cost.total_cmp(&b.cost))
            .then(a.edge.cmp(&b.edge))
    });
    // Single edges: the cheapest routes through an edge off the primary.
    let mut singles = (0..g.node_count)
        .into_par_iter()
        .filter(|r| from[*r] + to[*r] <= bound)
        .flat_map_iter(|ru| {
            let u = metric.node(ru as u32);
            let (from, to) = (&from, &to);
            (g.first_out[u as usize]..g.first_out[u as usize + 1]).filter_map(move |e| {
                let w = g.edge_target[e as usize];
                let c = costs[e as usize];
                if w == u || !c.is_finite() || excluded.contains(&e) {
                    return None;
                }
                let cost = from[ru] + c + to[rank(w)];
                (cost <= bound).then_some((cost, e))
            })
        })
        .collect::<Vec<_>>();
    let keep = VIA_FALLBACK_EDGES.min(singles.len());
    if keep > 0 && keep < singles.len() {
        singles.select_nth_unstable_by(keep - 1, |a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        singles.truncate(keep);
    }
    singles.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    candidates.extend(singles.into_iter().map(|(cost, edge)| ViaCandidate {
        edge,
        cost: f64::from(cost),
        plateau: 0.0,
    }));
    candidates
}

/// Checks for `metric`, from a few sets of nodes and either way, that a
/// potential's first reads lie in the runs [`CchPotentials::stored_ancestors`]
/// names (`ancestors`, where the metric is stored), and that
/// [`CchPotential::get_ahead`] gives what [`CchPotential::get`] does.
#[cfg(all(test, feature = "experimental-regions"))]
pub(crate) fn check_reads_ahead(
    metric: &CchMetric,
    file: &wayfarer_package::format::PackageFile,
    ancestors: impl Fn(&[u32]) -> Option<Vec<AncestorRun>>,
) {
    let n = metric.node_count() as u32;
    let ahead = &mut file.ahead();
    for (start, step) in [(0, n), (1, 7), (n / 2, 3), (0, 1)] {
        let nodes = (start..n).step_by(step as usize).collect::<Vec<_>>();
        let targets = nodes.iter().map(|node| (*node, 0.0)).collect::<Vec<_>>();
        let runs = ancestors(&nodes);
        for reversed in [false, true] {
            let [plain, hinted] = [(); 2].map(|()| RefCell::new(PotentialScratch::default()));
            let plain = CchPotential::new(metric, &targets, reversed, 1.0, &plain);
            if let Some(runs) = &runs {
                CchPotential::read_ahead_new(metric, reversed, runs, ahead);
                let s = plain.scratch.borrow();
                for rank in (0..n).filter(|rank| s.b[s.at(*rank)].is_finite()) {
                    let run = runs
                        .iter()
                        .find(|run| (run.ranks[0]..run.ranks[1]).contains(&rank))
                        .expect("a run holds the node");
                    if let MetricArcs::Search(arcs) = &metric.arcs {
                        let block = arcs.block_of(rank);
                        assert!(run.arcs[0] as usize <= block.start);
                        assert!(block.end <= run.arcs[1] as usize);
                        assert!(!arcs.words_at(block).is_empty());
                        assert_eq!(arcs.index_of(rank..rank + 1).len(), 1);
                    }
                }
            }
            let hinted = CchPotential::new(metric, &targets, reversed, 1.0, &hinted);
            for node in (0..n).rev() {
                let expected = plain.get(node).to_bits();
                assert_eq!(hinted.get_ahead(node, ahead).to_bits(), expected);
                assert_eq!(hinted.get_ahead(node, ahead).to_bits(), expected);
            }
        }
    }
}

/// Compares the potentials of every stored column, both directions, from
/// every node with plain node-level Dijkstra: (pairs compared, mismatches
/// beyond 1e-6 relative or above the true distance).
#[cfg(test)]
#[allow(clippy::needless_range_loop)]
pub(crate) fn exactness_mismatches(g: &Sections<'_>, potentials: &CchPotentials) -> (usize, usize) {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    #[derive(Clone, Copy, PartialEq)]
    struct Key(f64);
    impl Eq for Key {}
    impl PartialOrd for Key {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Key {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            self.0.total_cmp(&other.0)
        }
    }
    let n = g.node_count;
    let scratch = RefCell::new(PotentialScratch::default());
    let (mut pairs, mut mismatches) = (0usize, 0usize);
    for column in 0..potentials.stored_column_count() {
        let metric = potentials
            .stored_metric(g, column)
            .expect("a stored column");
        let mut cost = g.edge_cost[column * g.edge_count..(column + 1) * g.edge_count].to_vec();
        if metric.has_floors() {
            cost = turn_cost::with_floors(&cost, &turn_cost::turn_floors(g));
        }
        let mut forward = vec![Vec::new(); n];
        let mut reverse = vec![Vec::new(); n];
        for u in 0..n {
            for e in g.first_out[u]..g.first_out[u + 1] {
                let c = cost[e as usize];
                let v = g.edge_target[e as usize] as usize;
                if c.is_finite() && v != u {
                    forward[u].push((v as u32, c));
                    reverse[v].push((u as u32, c));
                }
            }
        }
        for root in 0..n as u32 {
            // Forward potential: distances to `root` (Dijkstra on the reverse
            // graph); reversed: distances from `root`.
            for reversed in [false, true] {
                let adjacency = if reversed { &forward } else { &reverse };
                let mut dist = vec![f64::INFINITY; n];
                let mut heap = BinaryHeap::new();
                dist[root as usize] = 0.0;
                heap.push((Reverse(Key(0.0)), root));
                while let Some((Reverse(Key(d)), u)) = heap.pop() {
                    if d > dist[u as usize] {
                        continue;
                    }
                    for (v, c) in &adjacency[u as usize] {
                        let value = d + f64::from(*c);
                        if value < dist[*v as usize] {
                            dist[*v as usize] = value;
                            heap.push((Reverse(Key(value)), *v));
                        }
                    }
                }
                let potential = CchPotential::new(metric, &[(root, 0.0)], reversed, 1.0, &scratch);
                for node in 0..n as u32 {
                    let truth = dist[node as usize];
                    let value = potential.distance(node);
                    pairs += 1;
                    let exact = if truth.is_finite() {
                        value <= truth + 1e-9 * truth.max(1.0)
                            && (truth - value).abs() <= 1e-6 * truth.max(1.0)
                    } else {
                        !value.is_finite()
                    };
                    if !exact {
                        mismatches += 1;
                    }
                }
            }
        }
    }
    (pairs, mismatches)
}

// -------------------------------------------------------------------------
// Compact metrics
// -------------------------------------------------------------------------

/// Rank → node, inverted from the ranks on first use: only matrices and
/// customization read it, and a stored metric's package leaves it out.
pub(crate) struct NodesByRank {
    rank: Arc<CchArray<u32>>,
    node: OnceLock<Vec<u32>>,
}

impl NodesByRank {
    pub(crate) fn of(rank: Arc<CchArray<u32>>) -> Self {
        Self {
            rank,
            node: OnceLock::new(),
        }
    }

    /// Bytes of heap, the ranks left out.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.node.get().map_or(0, |node| node.len() * 4)
    }
}

impl Deref for NodesByRank {
    type Target = [u32];

    #[inline]
    fn deref(&self) -> &[u32] {
        self.node.get_or_init(|| {
            let mut node = vec![0u32; self.rank.len()];
            for (v, r) in self.rank.iter().enumerate() {
                node[*r as usize] = v as u32;
            }
            node
        })
    }
}

/// A customized metric without its infinite arcs, each direction apart, with
/// the elimination tree: all the potentials need, without the topology. On a
/// turn graph most arcs are infinite at least one way (turns are directed,
/// and a column leaves many edges unusable), so this is a fraction of the
/// topology and metric it was made from.
pub(crate) struct CompactMetric {
    /// Node (package edge, for a turn graph) → rank.
    pub rank: Arc<CchArray<u32>>,
    /// Rank → node.
    pub node: Arc<NodesByRank>,
    /// By rank: the elimination-tree parent, or [`NO_NODE`].
    pub parent: Arc<CchArray<u32>>,
    /// Finite weights lower → higher rank.
    pub up: DirectedArcs,
    /// Finite weights higher → lower rank, by the lower rank.
    pub down: DirectedArcs,
    id: u64,
}

impl CompactMetric {
    /// The metric with the usable arcs `up` and `down`; `rank`, `node` and
    /// `parent` are the topology's order and elimination tree (shared by the
    /// metrics of one topology).
    pub(crate) fn new(
        (up, down): (DirectedArcs, DirectedArcs),
        rank: Arc<CchArray<u32>>,
        node: Arc<NodesByRank>,
        parent: Arc<CchArray<u32>>,
    ) -> Self {
        Self {
            rank,
            node,
            parent,
            up,
            down,
            id: NEXT_METRIC_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// Bytes of heap, the shared order and tree left out.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.up.heap_bytes() + self.down.heap_bytes()
    }

    pub(crate) fn node_count(&self) -> usize {
        self.parent.len()
    }
}

/// [`CchPotential`] on a [`CompactMetric`].
pub(crate) struct CompactPotential<'a> {
    metric: &'a CompactMetric,
    reversed: bool,
    factor: f64,
    scratch: &'a RefCell<PotentialScratch>,
}

impl<'a> CompactPotential<'a> {
    /// `targets` are (node, initial distance) pairs; `factor` scales the
    /// metric to the query's (≤ 1).
    pub(crate) fn new(
        metric: &'a CompactMetric,
        targets: &[(u32, f64)],
        reversed: bool,
        factor: f64,
        scratch: &'a RefCell<PotentialScratch>,
    ) -> Self {
        let potential = Self {
            metric,
            reversed,
            factor: factor * POTENTIAL_MARGIN,
            scratch,
        };
        let key = MemoKey {
            metric: metric.id,
            reversed,
            targets: targets
                .iter()
                .map(|(node, initial)| (*node, initial.to_bits()))
                .collect(),
        };
        if scratch.borrow().key.as_ref() != Some(&key) {
            potential.init(targets);
            scratch.borrow_mut().key = Some(key);
        }
        potential
    }

    fn init(&self, targets: &[(u32, f64)]) {
        let m = self.metric;
        let s = &mut *self.scratch.borrow_mut();
        s.begin(m.node_count());
        s.seed(
            targets
                .iter()
                .map(|(node, initial)| (m.rank[*node as usize], *initial)),
            |x| m.parent[x as usize],
        );
        // B(y) = min over downward arcs (y, x) of w(y -> x) + B(x) (forward;
        // reversed: w(x -> y)).
        let toward = if self.reversed { &m.up } else { &m.down };
        for i in 0..s.ancestors.len() {
            let x = s.ancestors[i];
            let bx = s.b[s.at(x)];
            if bx.is_finite() {
                let arcs = toward.arcs(x as usize);
                s.push(bx, &toward.head[arcs.clone()], &toward.weight[arcs]);
            }
        }
    }

    /// The potential at `node` (infinite: no target reachable), scaled.
    #[inline]
    pub(crate) fn get(&self, node: u32) -> f64 {
        let m = self.metric;
        let r = m.rank[node as usize];
        let s = &mut *self.scratch.borrow_mut();
        let mut value = s.pot[s.at(r)];
        if value.is_nan() {
            s.open_path(r, |x| m.parent[x as usize]);
            let away = if self.reversed { &m.down } else { &m.up };
            for i in (0..s.path.len()).rev() {
                let x = s.path[i];
                let at = s.at_mut(x);
                let arcs = away.arcs(x as usize);
                value = s.pull(s.b[at], &away.head[arcs.clone()], &away.weight[arcs]);
                s.pot[at] = value;
            }
        }
        if value < f64::INFINITY {
            value * self.factor
        } else {
            f64::INFINITY
        }
    }
}
