//! Edge-based (turn-expanded) CCH potentials: lower bounds that count turn
//! costs and simple turn restrictions, for the edge-based searches of
//! `package::search`.
//!
//! The node-based potentials of `package::cch` bound a search whose labels
//! sit on directed edges with a metric over nodes, which cannot see turn
//! costs: on regional drives they reach about 98% of the path cost, and the
//! searches visit about seven times the path's edges. Here the CCH is built
//! on the turn graph instead (`wayfarer_package::turn_cch`: a vertex per
//! package edge, an arc per turn, in an order derived from the stored node
//! order), so no package format change is needed: the topology is built from
//! an open package on first use.
//!
//! **Metric.** A turn `e → f` weighs `turn(e, f) + c(f)` (the "head" model:
//! vertex `e` stands for the end of edge `e`), with `turn` the package's
//! legacy turn cost (the cost the searches add, without a request's
//! transition costs, which only add) and `c` a stored cost column. A turn
//! the profile's simple restrictions ban, or onto an edge the column cannot
//! use, is infinite. Complex (via-way) restrictions are left out: they only
//! remove paths, so the distances stay lower bounds. Weights are rounded
//! down to f32, as the node metric's.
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

use std::sync::{Arc, Mutex, OnceLock};

use rayon::prelude::*;
use wayfarer_package::cch::{CchArcs, CchGraph, CustomizationArrays};
use wayfarer_package::turn_cch::{DerivedOrder, TurnGraph, derived_ranks};

use super::cch::{CchTopology, CompactMetric, StoredMetric};
use super::{SearchGraph, Sections};

/// What [`TurnPotentials::build`] built, and how long it took.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct TurnPotentialStats {
    /// Turn-graph vertices (package edges).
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

/// The metrics' identity: a stored column under a profile's restrictions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TurnMetricKey {
    pub column: usize,
    pub profile_bit: u16,
}

/// The turn graph's order and elimination tree, and its metrics, customized
/// on first use. The topology (arcs and customization arrays) is built for
/// a customization and dropped after it unless kept (see
/// [`TurnPotentials::keep_topology`]): the metrics keep only their finite
/// arcs ([`CompactMetric`]), a fraction of the topology.
pub(crate) struct TurnPotentials {
    /// Per package edge, where its turns start (the turn graph's CSR).
    first_turn: Vec<u32>,
    /// Package edge → rank.
    rank: Arc<Vec<u32>>,
    /// By rank, the elimination-tree parent.
    parent: Arc<Vec<u32>>,
    topology: Mutex<Option<Arc<CchTopology>>>,
    keep_topology: bool,
    stats: TurnPotentialStats,
    metrics: Mutex<Vec<(TurnMetricKey, Arc<StoredMetric<CompactMetric>>)>>,
}

impl TurnPotentials {
    /// The turn graph of `g` in the order derived from its node order;
    /// `None` without a node order, or when the turns or the arcs outgrow
    /// 32-bit (31-bit) ids. `keep_topology`: keep the arcs and the
    /// customization arrays for later customizations.
    pub(crate) fn build(g: &Sections<'_>, keep_topology: bool) -> Option<Self> {
        let (topology, mut stats) = Self::build_topology(g)?;
        let n = topology.node_count();
        let rank = (0..n as u32)
            .into_par_iter()
            .map(|e| topology.order.rank(e))
            .collect::<Vec<_>>();
        let parent = (0..n).into_par_iter().map(|x| topology.parent(x)).collect();
        let first_turn = wayfarer_package::turn_cch::turn_offsets(&node_graph(g))?;
        stats.vertex_count = n;
        Some(Self {
            first_turn,
            rank: Arc::new(rank),
            parent: Arc::new(parent),
            topology: Mutex::new(Some(Arc::new(topology))),
            keep_topology,
            stats,
            metrics: Mutex::new(Vec::new()),
        })
    }

    /// The topology and its customization arrays.
    fn build_topology(g: &Sections<'_>) -> Option<(CchTopology, TurnPotentialStats)> {
        #[cfg(test)]
        wayfarer_package::cch::use_small_batches();
        let started = crate::clock::Stopwatch::start();
        let node_rank = g.cch_ranks()?;
        let graph = node_graph(g);
        let order = match crate::debug::turn_order().as_deref() {
            Some("tail") => DerivedOrder::Tail,
            _ => DerivedOrder::Head,
        };
        let turns = TurnGraph::build(&graph)?;
        let ranks = derived_ranks(&graph, &node_rank, order);
        drop(node_rank);
        let order_ms = started.elapsed_ms();
        let arcs = CchArcs::build(&turns.graph(), Some(&ranks))?;
        drop(ranks);
        let arrays = CustomizationArrays::build(&turns.graph(), &arcs)?;
        let stats = TurnPotentialStats {
            vertex_count: g.edge_count,
            turn_count: turns.arc_target.len(),
            arc_count: arcs.arc_count(),
            elimination_tree_height: arrays.level_count(),
            order_ms,
            topology_ms: started.elapsed_ms() - order_ms,
            ..Default::default()
        };
        Some((CchTopology::from_built(arcs, arrays), stats))
    }

    /// The topology, built again if it was dropped.
    fn topology(&self, g: &Sections<'_>) -> Option<Arc<CchTopology>> {
        let mut held = self.topology.lock().ok()?;
        if held.is_none() {
            *held = Some(Arc::new(Self::build_topology(g)?.0));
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
    pub(crate) fn hold_topology(&self, g: &Sections<'_>) -> Option<Arc<CchTopology>> {
        self.topology(g)
    }

    /// The metric of stored column `key.column` under `key.profile_bit`'s
    /// restrictions, customized on first use; `None` without that column.
    pub(crate) fn metric(&self, g: &SearchGraph<'_>, key: TurnMetricKey) -> Option<TurnMetric> {
        let cost = g
            .edge_cost
            .get(key.column * g.edge_count..(key.column + 1) * g.edge_count)?;
        let slot = {
            let mut metrics = self.metrics.lock().ok()?;
            match metrics.iter().find(|(k, _)| *k == key) {
                Some((_, slot)) => slot.clone(),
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
                let weights = self.turn_weights(g, cost, key.profile_bit);
                let metric = topology.customize(g, &weights);
                drop(weights);
                CompactMetric::new(&topology, &metric, self.rank.clone(), self.parent.clone())
            });
            drop(topology);
            self.release_topology();
        }
        Some(TurnMetric { slot })
    }

    /// Per turn, its weight: `turn(e, f) + cost(f)` rounded down to f32,
    /// infinite for a banned turn or onto an unusable edge.
    pub(crate) fn turn_weights(&self, g: &SearchGraph<'_>, cost: &[f32], profile_bit: u16) -> Vec<f32> {
        let mut weights = vec![f32::INFINITY; *self.first_turn.last().unwrap_or(&0) as usize];
        const CHUNK: usize = 1 << 13;
        let m = g.edge_count;
        let first = &self.first_turn;
        let mut chunks = Vec::new();
        let mut rest = weights.as_mut_slice();
        let mut start = 0;
        while start < m {
            let end = (start + CHUNK).min(m);
            let (chunk, tail) = rest.split_at_mut((first[end] - first[start]) as usize);
            chunks.push((start, end, chunk));
            rest = tail;
            start = end;
        }
        chunks.into_par_iter().for_each(|(start, end, chunk)| {
            let mut at = 0;
            for e in start..end {
                let head = g.edge_target[e] as usize;
                for f in g.first_out[head]..g.first_out[head + 1] {
                    let c = cost[f as usize];
                    chunk[at] = if !c.is_finite() || g.simple_restricted(e as u32, f, profile_bit) {
                        f32::INFINITY
                    } else {
                        round_down(g.legacy_turn_cost(e as u32, f) + f64::from(c))
                    };
                    at += 1;
                }
            }
        });
        weights
    }

    /// Statistics: the topology's, and the metrics customized so far.
    pub(crate) fn stats(&self) -> TurnPotentialStats {
        let mut stats = self.stats.clone();
        stats.heap_bytes = (self.first_turn.len() + self.rank.len() + self.parent.len()) * 4
            + self
                .topology
                .lock()
                .ok()
                .and_then(|held| held.as_ref().map(|t| t.heap_size()))
                .unwrap_or(0);
        if let Ok(metrics) = self.metrics.lock() {
            for (_, slot) in metrics.iter() {
                if let Some((metric, ms)) = slot.built() {
                    if stats.metric_count == 0 {
                        stats.finite_arcs = [
                            metric.up.head.len(),
                            metric.down.head.len(),
                            0,
                        ];
                    }
                    stats.metric_count += 1;
                    stats.customize_ms += ms;
                    stats.heap_bytes += metric.heap_bytes();
                }
            }
        }
        stats
    }
}

/// `g`'s node graph.
fn node_graph<'g>(g: &Sections<'g>) -> CchGraph<'g> {
    CchGraph {
        first_out: g.first_out,
        edge_target: g.edge_target,
        lone_in_edge: g.lone_in_edge,
        lone_in_present: g.lone_in_present,
    }
}

/// A customized turn metric, kept alive while a search uses it.
#[derive(Clone)]
pub(crate) struct TurnMetric {
    slot: Arc<StoredMetric<CompactMetric>>,
}

impl TurnMetric {
    pub(crate) fn metric(&self) -> &CompactMetric {
        self.slot.built().expect("customized before it is handed out").0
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
            .get_or_init(|| TurnPotentials::build(g, self.keep_topology).map(Arc::new))
            .as_ref()
    }
}

fn round_down(value: f64) -> f32 {
    let rounded = value as f32;
    if f64::from(rounded) > value {
        rounded.next_down()
    } else {
        rounded
    }
}
