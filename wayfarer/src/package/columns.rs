//! Cost columns for requests whose costing differs from the stored
//! default-option columns: non-default `RouteCostingOptions`, the strict
//! destination-only pass, and profiles the package has no column for.
//!
//! A derived column is computed once per (profile, normalized options,
//! destination-only policy) by running the costing function
//! ([`CostingPolicy::edge_cost_inputs`]) over every edge's stored attributes,
//! so its weights are the record weights cast to f32, exactly like the stored
//! columns. Columns ignore conditional tags and are keyed without the
//! evaluation time: a request that evaluates them costs the few edges that
//! carry them at its own time, as sparse cost and duration overrides on the
//! column (`analysis::conditional_overrides`), so requests at different times
//! share one column. Columns are kept in a small LRU (its capacity is set by
//! the package's memory profile).
//!
//! Where nothing needs a scan of every edge, a column is not costed up
//! front: the strict column of a stored column's options is that column
//! with a destination-only bit per edge, and a column under penalty options
//! (the avoid options, `prefer_paved`, `prefer_known_route_refs`,
//! `allow_ford`) on a profile with its own stored column is bounded by the
//! costing algebra ([`least_cost_ratio`]). Both are read a page of 1,024
//! edges at a time, computed when a search first reads it, so a first
//! request costs only the pages it touches.
//!
//! Walking costs read slopes on a package with elevation, where the stored
//! on-foot column, costed before the heights are sampled, is flat. A slope
//! only adds time ([`walking_time_factor`]), so the flat column bounds the
//! slope-aware one, which is read a page at a time in the same way, under
//! default options too ([`RoutingPackage::stored_costs_hold`]). What bounds
//! its searches is the potentials of the default costs with slopes
//! ([`PotentialBase::Slopes`]), which know the hills.
//!
//! [`walking_time_factor`]: wayfarer_costing::walking_time_factor
//!
//! CCH potentials stay lower bounds by scaling: with `r = min_e derived_e /
//! base_e` over the edges the derived column can use, every derived path
//! costs at least `r` times its base-column cost, so `r` times a potential of
//! the base column is admissible (turn costs are unchanged, and `r` is at
//! most 1 where the potential counts their floors). The stored column cannot bound a derived column that can use
//! an edge it cannot.
//!
//! Where that ratio is poor (Emergency and Tracked, whose tracks cost a
//! fraction of Wheeled's), or the stored column cannot bound the column at
//! all (SAR relaxations open edges it cannot use), the column is bounded by
//! potentials of its profile's own metric instead (see [`metric_costs`]),
//! customized at first use and shared by every column of the same profile
//! and costing options (the strict destination-only pass, SAR columns; R5
//! columns share a metric of their own, with every path at R5's package
//! minimum factor).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::cch::{CchPotentials, MetricCosts};
use super::{RoutingPackage, SearchGraph, chord_m};
use crate::costing::{CostingPolicy, EdgeCostDecision, EdgeCostInputs, JunctionDelay};
use crate::query_pool::{Builds, build_shared};
use crate::types::{MobilityProfile, RouteCostingOptions, RouteOptions};
use wayfarer_costing::slopes::{WALKING_PROFILES, WalkingCosts};
use wayfarer_package::edges::EdgeDurations;
use wayfarer_package::format::{ColumnPieceKinds, PieceKind, PieceKinds};
use wayfarer_package::sar::{LegalValue, SarEdgeRelaxations, SarPathClass, SarPathRelaxation};

/// Safety margin on potential factors against rounding in f32 weights.
const FACTOR_MARGIN: f64 = 1.0 - 1e-6;

/// A derived column whose stored column's potentials would be scaled below
/// this is bounded by its own metric's (see [`metric_costs`]).
const OWN_METRIC_BELOW_FACTOR: f64 = 0.9;

/// Edges per page of a column computed a page at a time ([`PagedValues`],
/// [`PagedMask`]): 2^10, 8 KiB of costs and durations.
const PAGE_BITS: u32 = 10;
const PAGE_EDGES: usize = 1 << PAGE_BITS;
const PAGE_WORDS: usize = PAGE_EDGES / 64;

/// One page of a [`PagedValues`]: each edge's (cost, duration).
type ValuePage = [[f32; 2]; PAGE_EDGES];

/// A paged part of a column with the graph its pages are computed from.
pub(crate) struct Paged<'c, T> {
    pages: &'c T,
    view: &'c SearchGraph<'c>,
}

impl<T> Clone for Paged<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Paged<'_, T> {}

/// Borrowed view of one cost column, as the searches read it.
#[derive(Clone, Copy)]
pub(crate) struct CostColumn<'c> {
    pub cost: &'c [f32],
    pub duration: EdgeDurations<'c>,
    /// Edges this column cannot use although `cost` and `duration` give
    /// them values, one bit per edge (a stored column read with some edges
    /// masked, see [`DerivedValues::Masked`]).
    pub blocked: Option<Paged<'c, PagedMask>>,
    /// A derived column's costs and durations, computed a page at a time
    /// (see [`DerivedValues::Paged`]); `cost` and `duration` are then empty.
    paged: Option<Paged<'c, PagedValues>>,
    /// Per-request durations replacing the column's (conditional tags
    /// evaluated at the request's time; costs go through the searches' cost
    /// overrides).
    pub duration_overrides: Option<&'c FxHashMap<u32, f32>>,
    /// Admissible cost per metre of straight-line distance.
    pub heuristic_cost_per_m: f64,
    /// The profile's junction delay model; `None` for walking profiles (see
    /// `SearchGraph::junction_delay`).
    pub junction: Option<JunctionDelay>,
    /// The metric whose CCH potentials bound this column, and the factor to
    /// scale them by: every edge this column can use is usable there and
    /// costs at least `factor` times as much.
    pub potential: Option<(PotentialBase, f64)>,
}

/// The metric a column's CCH potentials are customized on.
// A metric key carries its costing options; there is one per column.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PotentialBase {
    /// A stored cost column (customized with the potentials).
    Stored(usize),
    /// A walking profile's default costs with slopes
    /// ([`CchPotentials::slope_metric`]).
    Slopes(MobilityProfile),
    /// A profile's own metric (see [`metric_costs`]), customized on first
    /// use.
    Metric(MetricKey),
}

impl<'c> CostColumn<'c> {
    #[inline]
    pub(crate) fn cost(&self, edge: u32) -> f32 {
        if let Some(paged) = self.paged {
            return paged.pages.page(paged.view, edge)[edge as usize % PAGE_EDGES][0];
        }
        if self.is_blocked(edge) {
            return f32::INFINITY;
        }
        self.cost[edge as usize]
    }

    /// Whether the costs and durations are stored column `stored`'s,
    /// destination-only edges aside.
    pub(crate) fn is_stored(&self, view: &SearchGraph<'_>, stored: usize) -> bool {
        let stored = stored_column(view, stored);
        self.paged.is_none()
            && std::ptr::eq(self.cost, stored.cost)
            && self.duration.same(&stored.duration)
    }

    /// The column with the stored values of the edges it blocks.
    pub(crate) fn unmasked(self) -> Self {
        Self {
            blocked: None,
            ..self
        }
    }

    #[inline]
    fn is_blocked(&self, edge: u32) -> bool {
        self.blocked.is_some_and(|blocked| {
            let words = blocked.pages.page(blocked.view, edge);
            words[edge as usize % PAGE_EDGES / 64] & (1 << (edge % 64)) != 0
        })
    }

    #[inline]
    pub(crate) fn duration(&self, edge: u32) -> f32 {
        if let Some(overrides) = self.duration_overrides
            && let Some(duration) = overrides.get(&edge)
        {
            return *duration;
        }
        if let Some(paged) = self.paged {
            return paged.pages.page(paged.view, edge)[edge as usize % PAGE_EDGES][1];
        }
        if self.is_blocked(edge) {
            return f32::INFINITY;
        }
        self.duration.get(edge as usize)
    }

    /// The [`Self::cost`] and [`Self::duration`] of `edge`.
    #[inline]
    pub(crate) fn values(&self, edge: u32) -> (f32, f32) {
        if self.duration_overrides.is_some() {
            return (self.cost(edge), self.duration(edge));
        }
        if let Some(paged) = self.paged {
            let [cost, duration] = paged.pages.page(paged.view, edge)[edge as usize % PAGE_EDGES];
            return (cost, duration);
        }
        if self.is_blocked(edge) {
            return (f32::INFINITY, f32::INFINITY);
        }
        (self.cost[edge as usize], self.duration.get(edge as usize))
    }

    /// Whether a look at `edge`'s cost alone shows that the column can't use
    /// it.
    #[inline]
    pub(crate) fn is_closed(&self, edge: u32) -> bool {
        self.paged.is_none() && self.cost[edge as usize] == f32::INFINITY
    }

    /// Reads the memory [`Self::values`] will for `edge`, but for the parts
    /// [`wayfarer_package::format::Sections::touch_edge`] and a read of its length do.
    #[inline]
    pub(crate) fn touch(&self, edge: u32) -> u32 {
        if self.paged.is_some() {
            return self.values(edge).0.to_bits();
        }
        self.cost[edge as usize].to_bits()
            ^ self.duration.touch(edge as usize)
            ^ u32::from(self.is_blocked(edge))
    }

    /// This column with `overrides` replacing its durations.
    pub(crate) fn with_durations(self, overrides: &'c FxHashMap<u32, f32>) -> Self {
        Self {
            duration_overrides: (!overrides.is_empty()).then_some(overrides),
            ..self
        }
    }
}

pub(crate) struct DerivedColumn {
    values: DerivedValues,
    heuristic_cost_per_m: f64,
    junction: Option<JunctionDelay>,
    /// Time spent deriving the column (diagnostics).
    pub build_ms: f64,
    /// The piece kinds the route search walks with (see [`ColumnMarks`]).
    marks: Option<ColumnMarks>,
    /// See [`CostColumn::potential`].
    pub(crate) potential: Option<(PotentialBase, f64)>,
    /// A stored column in which no edge costs more, with no margin.
    #[cfg(feature = "experimental-regions")]
    floor: Option<usize>,
}

/// A derived column's costs and durations.
enum DerivedValues {
    /// One of each per edge (8 bytes per edge), costed when the column was
    /// derived.
    Owned { cost: Vec<f32>, duration: Vec<f32> },
    /// Stored column `column`, with the edges whose bits are set in
    /// `blocked` unusable (1 bit per edge, a page at a time): the strict
    /// destination-only column of a stored column's options.
    Masked { column: usize, blocked: PagedMask },
    /// Costed a page of edges at a time, when a search first reads one: a
    /// column whose bound needs no scan (see [`least_cost_ratio`]).
    /// Boxed: it holds the column's costing options.
    Paged(Box<PagedValues>),
}

impl DerivedColumn {
    /// The costs and durations of a column costed edge by edge when it was
    /// derived ([`derive_column`]).
    pub(crate) fn owned_values(&self) -> (&[f32], &[f32]) {
        match &self.values {
            DerivedValues::Owned { cost, duration } => (cost, duration),
            _ => panic!("the column holds no values of its own"),
        }
    }

    /// Whether the column is read a page at a time (paged or masked).
    #[cfg(test)]
    pub(crate) fn is_paged(&self) -> bool {
        !matches!(self.values, DerivedValues::Owned { .. })
    }

    /// Bytes held for the column's values: every edge's for a column costed
    /// when derived, the pages read so far for a paged one (with its page
    /// table).
    pub(crate) fn value_bytes(&self) -> usize {
        match &self.values {
            DerivedValues::Owned { cost, duration } => (cost.len() + duration.len()) * 4,
            DerivedValues::Masked { blocked, .. } => blocked.heap_bytes(),
            DerivedValues::Paged(pages) => pages.heap_bytes(),
        }
    }
}

/// The destination-only edges, one bit per edge, a page of
/// [`PAGE_EDGES`] edges at a time.
pub(crate) struct PagedMask {
    pages: Box<[OnceLock<Box<[u64; PAGE_WORDS]>>]>,
    /// Pages set so far.
    filled: AtomicUsize,
}

/// Whether a masked column (see [`DerivedValues::Masked`]) blocks `edge`:
/// a destination-only edge.
pub(crate) fn masks(view: &SearchGraph<'_>, edge: usize) -> bool {
    wayfarer_costing::turns::destination_only(view, edge)
}

impl PagedMask {
    fn new(edge_count: usize) -> Self {
        Self {
            pages: (0..edge_count.div_ceil(PAGE_EDGES))
                .map(|_| OnceLock::new())
                .collect(),
            filled: AtomicUsize::new(0),
        }
    }

    /// The page table and the pages set so far, in bytes.
    fn heap_bytes(&self) -> usize {
        size_of_val(&*self.pages)
            + self.filled.load(Ordering::Relaxed) * size_of::<[u64; PAGE_WORDS]>()
    }

    /// The bits of the page holding `edge`, set when first read.
    #[inline]
    fn page(&self, view: &SearchGraph<'_>, edge: u32) -> &[u64; PAGE_WORDS] {
        let page = edge as usize >> PAGE_BITS;
        self.pages[page].get_or_init(|| {
            self.filled.fetch_add(1, Ordering::Relaxed);
            let mut words = Box::new([0u64; PAGE_WORDS]);
            let first = page * PAGE_EDGES;
            for edge in first..(first + PAGE_EDGES).min(view.edge_count) {
                if masks(view, edge) {
                    let offset = edge - first;
                    words[offset / 64] |= 1 << (offset % 64);
                }
            }
            words
        })
    }
}

/// A derived column's costs and durations, a page of [`PAGE_EDGES`] edges
/// at a time, costed from the attribute sections when first read.
pub(crate) struct PagedValues {
    key: ColumnKey,
    pages: Box<[OnceLock<Box<ValuePage>>]>,
    /// Pages costed so far.
    filled: AtomicUsize,
}

impl PagedValues {
    fn new(key: ColumnKey, edge_count: usize) -> Self {
        Self {
            key,
            pages: (0..edge_count.div_ceil(PAGE_EDGES))
                .map(|_| OnceLock::new())
                .collect(),
            filled: AtomicUsize::new(0),
        }
    }

    /// The (cost, duration) pairs of the page holding `edge`, costed when
    /// first read, exactly as [`derive_column_from`] costs every edge.
    #[inline]
    fn page(&self, view: &SearchGraph<'_>, edge: u32) -> &ValuePage {
        let page = edge as usize >> PAGE_BITS;
        self.pages[page].get_or_init(|| {
            self.filled.fetch_add(1, Ordering::Relaxed);
            let key = self.key;
            let options = RouteOptions {
                costing: key.costing,
                ..RouteOptions::default()
            };
            let policy = CostingPolicy::with_destination_only_policy(
                key.profile,
                &options,
                key.allow_destination_only,
            )
            .with_sar_relaxations(key.sar);
            let bit = view.profile_bit(key.profile);
            let mask = key.profile.mobility_mode_mask();
            let mut values = Box::new([[f32::INFINITY; 2]; PAGE_EDGES]);
            let first = page * PAGE_EDGES;
            let last = (first + PAGE_EDGES).min(view.edge_count);
            for edge in first..last {
                let inputs = view.cost_inputs(edge as u32, bit, mask);
                if let EdgeCostDecision::Allowed(costed) = policy.edge_cost_inputs(&inputs) {
                    values[edge - first] = [costed.cost as f32, costed.duration_s as f32];
                }
            }
            if key.costing.conditional_restriction_eval_at_ms.is_some() {
                let conditional = view.conditional_edges;
                let start = conditional.partition_point(|edge| (*edge as usize) < first);
                for edge in conditional[start..]
                    .iter()
                    .take_while(|edge| (**edge as usize) < last)
                {
                    values[*edge as usize - first] =
                        match view.edge_cost_decision(&policy, *edge, bit, mask) {
                            EdgeCostDecision::Allowed(costed) => {
                                [costed.cost as f32, costed.duration_s as f32]
                            }
                            _ => [f32::INFINITY; 2],
                        };
                }
            }
            values
        })
    }

    /// The page table and the pages costed so far, in bytes.
    fn heap_bytes(&self) -> usize {
        size_of_val(&*self.pages) + self.filled.load(Ordering::Relaxed) * size_of::<ValuePage>()
    }
}

/// The piece kinds valid for a derived column: those of the stored column
/// that bounds it (wheeled for vehicles, on-foot for walkers), less
/// every piece that an edge the derived column opens touches.
///
/// The walks (`search::Run::walk_forward`) rely only on what a marked node
/// sees: at most two usable core neighbours (a chain node) or a dead-end
/// tree below it of single segments, no turn round without a U-turn, no
/// restriction via it (any profile). A column that can use only edges the
/// stored column can use keeps every one of these at every marked node: it
/// is the stored column with some edges blocked, which the walks handle as
/// they handle a request's blocks. An edge the stored column cannot use
/// changes what its end nodes see, and every marked node of their pieces
/// (the flood over marked nodes along the derived column's usable arcs,
/// both ways, closed as the walks move) loses its mark.
enum ColumnMarks {
    /// The derived column uses no edge the stored column cannot: its marks.
    Stored(usize),
    /// `[node / 64]` chain and tree bits of the stored column, less the
    /// pieces opened edges touch.
    Own { chain: Vec<u64>, tree: Vec<u64> },
}

impl ColumnMarks {
    /// The marks valid for `cost`, a column derived beside stored column
    /// `column`; `None` when the package has no piece kinds.
    fn new(view: &SearchGraph<'_>, cost: CostColumn<'_>, column: usize) -> Option<Self> {
        let kinds = view.piece_kinds.column(column)?;
        let edge_count = view.edge_count;
        let stored = &view.edge_cost[column * edge_count..(column + 1) * edge_count];
        let opened = stored
            .par_iter()
            .enumerate()
            .filter(|(edge, stored)| cost.cost(*edge as u32).is_finite() && !stored.is_finite())
            .map(|(edge, _)| edge as u32)
            .collect::<Vec<_>>();
        if opened.is_empty() {
            return Some(Self::Stored(column));
        }
        let words = view.node_count.div_ceil(64);
        let (mut chain, mut tree) = (vec![0u64; words], vec![0u64; words]);
        for node in 0..view.node_count as u32 {
            let (word, bit) = (node as usize / 64, 1u64 << (node % 64));
            match kinds.kind(node) {
                PieceKind::Chain => chain[word] |= bit,
                PieceKind::Tree => tree[word] |= bit,
                PieceKind::Other => {}
            }
        }
        let mut queue = opened
            .iter()
            .flat_map(|edge| {
                [
                    view.edge_source(*edge as usize),
                    view.edge_target(*edge as usize),
                ]
            })
            .collect::<Vec<_>>();
        while let Some(node) = queue.pop() {
            let (word, bit) = (node as usize / 64, 1u64 << (node % 64));
            if (chain[word] | tree[word]) & bit == 0 {
                continue;
            }
            chain[word] &= !bit;
            tree[word] &= !bit;
            let node = node as usize;
            let out = (view.first_out[node]..view.first_out[node + 1])
                .filter(|edge| cost.cost(*edge).is_finite())
                .map(|edge| view.edge_target(edge as usize));
            let into = view
                .in_edges(node)
                .filter(|(edge, _)| cost.cost(*edge).is_finite())
                .map(|(_, source)| source);
            queue.extend(out.chain(into));
        }
        Some(Self::Own { chain, tree })
    }
}

/// A request's cost column: a stored one or a shared derived one.
#[derive(Clone)]
pub(crate) enum ColumnHandle {
    Stored {
        column: usize,
        heuristic_cost_per_m: f64,
        junction: Option<JunctionDelay>,
    },
    Derived(Arc<DerivedColumn>),
}

impl ColumnHandle {
    /// The column, with the metric of the stored column whose potentials
    /// bound it customized: here, before a matrix fans its cells out over
    /// the threads, the customization itself runs in parallel (see
    /// `cch::StoredMetric`).
    pub(crate) fn column<'a>(&'a self, view: &'a SearchGraph<'a>) -> CostColumn<'a> {
        let column = self.column_only(view);
        match (view.cch, column.potential) {
            (Some(potentials), Some((PotentialBase::Stored(stored), _))) => {
                potentials.stored_metric(view, stored);
            }
            (Some(potentials), Some((PotentialBase::Slopes(profile), _))) => {
                potentials.slope_metric(view, profile);
            }
            _ => {}
        }
        column
    }

    /// The column for a search that bounds with no potentials.
    pub(crate) fn column_only<'a>(&'a self, view: &'a SearchGraph<'a>) -> CostColumn<'a> {
        match self {
            Self::Stored {
                column,
                heuristic_cost_per_m,
                junction,
            } => {
                let mut column_view = stored_column(view, *column);
                column_view.heuristic_cost_per_m = *heuristic_cost_per_m;
                column_view.junction = *junction;
                column_view
            }
            Self::Derived(derived) => derived.column(view),
        }
    }
}

/// Stored column `column` as the searches read it, bounded by its own
/// potentials (its heuristic factor and junction model are the caller's).
fn stored_column<'a>(view: &SearchGraph<'a>, column: usize) -> CostColumn<'a> {
    let range = column * view.edge_count..(column + 1) * view.edge_count;
    CostColumn {
        cost: &view.edge_cost[range],
        duration: view.edge_durations(column),
        blocked: None,
        paged: None,
        duration_overrides: None,
        heuristic_cost_per_m: 0.0,
        junction: None,
        potential: Some((PotentialBase::Stored(column), 1.0)),
    }
}

impl DerivedColumn {
    /// The column as the searches read it.
    fn column<'a>(&'a self, view: &'a SearchGraph<'a>) -> CostColumn<'a> {
        let (cost, duration, blocked, paged): (&[f32], _, _, _) = match &self.values {
            DerivedValues::Owned { cost, duration } => {
                (cost, EdgeDurations::Wide(duration), None, None)
            }
            DerivedValues::Masked { column, blocked } => {
                let stored = stored_column(view, *column);
                let blocked = Paged {
                    pages: blocked,
                    view,
                };
                (stored.cost, stored.duration, Some(blocked), None)
            }
            DerivedValues::Paged(pages) => (
                &[],
                EdgeDurations::Wide(&[]),
                None,
                Some(Paged {
                    pages: &**pages,
                    view,
                }),
            ),
        };
        CostColumn {
            cost,
            duration,
            blocked,
            paged,
            duration_overrides: None,
            heuristic_cost_per_m: self.heuristic_cost_per_m,
            junction: self.junction,
            potential: self.potential,
        }
    }
}

impl ColumnHandle {
    /// Whether the stored column this column's piece kinds were classified
    /// on (see [`ColumnMarks`]) can use `edge`: an override opening such an
    /// edge keeps the walks exact, the request still using only edges that
    /// column can (a strict pass's destination-only pockets). False for a
    /// derived column with its own marks.
    pub(crate) fn classified_usable(&self, view: &SearchGraph<'_>, edge: u32) -> bool {
        let column = match self {
            Self::Stored { column, .. } => *column,
            Self::Derived(derived) => match derived.marks.as_ref() {
                Some(ColumnMarks::Stored(column)) => *column,
                _ => return false,
            },
        };
        view.edge_cost[column * view.edge_count + edge as usize].is_finite()
    }

    /// The stored column this column is, or costs every edge at least as much
    /// as with no margin (walking slopes on the flat column): what is
    /// precomputed on that column (its metric, a container's portal bounds)
    /// bounds this one unscaled.
    #[cfg(feature = "experimental-regions")]
    pub(crate) fn bounding_stored_column(&self) -> Option<usize> {
        match self {
            Self::Stored { column, .. } => Some(*column),
            Self::Derived(derived) => derived.floor,
        }
    }

    /// The piece kinds the route search may walk with on this column (see
    /// [`ColumnMarks`]), if the package has them.
    pub(crate) fn piece_kinds<'a>(
        &'a self,
        view: &SearchGraph<'a>,
    ) -> Option<ColumnPieceKinds<'a>> {
        match self {
            Self::Stored { column, .. } => view.piece_kinds.column(*column),
            Self::Derived(derived) => match derived.marks.as_ref()? {
                ColumnMarks::Stored(column) => view.piece_kinds.column(*column),
                ColumnMarks::Own { chain, tree } => {
                    PieceKinds::new(chain, tree, view.node_count).column(0)
                }
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ColumnKey {
    pub(super) profile: MobilityProfile,
    pub(super) costing: RouteCostingOptions,
    pub(super) allow_destination_only: bool,
    /// A SAR request's R1 and R2: the edges they open, at their factors.
    pub(super) sar: Option<SarEdgeRelaxations>,
}

pub(crate) struct DerivedColumnCache {
    /// Least recently used first.
    entries: Mutex<Vec<(ColumnKey, Arc<DerivedColumn>)>>,
    /// Columns kept (each is 8 bytes per edge, ~20 MB regionally).
    capacity: usize,
    /// The columns being derived.
    builds: Builds<ColumnKey>,
    /// Columns derived so far.
    #[cfg(test)]
    pub(super) derived: AtomicUsize,
}

impl DerivedColumnCache {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            capacity,
            builds: Builds::default(),
            #[cfg(test)]
            derived: Default::default(),
        }
    }

    fn get(&self, key: &ColumnKey) -> Option<Arc<DerivedColumn>> {
        let mut entries = self.entries.lock().ok()?;
        let position = entries.iter().position(|(entry, _)| entry == key)?;
        let entry = entries.remove(position);
        let column = entry.1.clone();
        entries.push(entry);
        Some(column)
    }

    /// Bytes held by the kept columns' values.
    pub(crate) fn value_bytes(&self) -> usize {
        self.entries.lock().map_or(0, |entries| {
            entries.iter().map(|(_, column)| column.value_bytes()).sum()
        })
    }

    /// Drops the least recently used column; false when none is kept. A
    /// search still reading it keeps it until it ends.
    pub(crate) fn evict_oldest(&self) -> bool {
        self.entries.lock().is_ok_and(|mut entries| {
            let any = !entries.is_empty();
            if any {
                entries.remove(0);
            }
            any
        })
    }

    fn insert(&self, key: ColumnKey, column: Arc<DerivedColumn>) -> Arc<DerivedColumn> {
        let Ok(mut entries) = self.entries.lock() else {
            return column;
        };
        // Another thread may have derived the same column meanwhile.
        if let Some(existing) = entries.iter().find(|(entry, _)| *entry == key) {
            return existing.1.clone();
        }
        if self.capacity == 0 {
            return column;
        }
        if entries.len() >= self.capacity {
            entries.remove(0);
        }
        entries.push((key, column.clone()));
        column
    }
}

/// A profile's own metric (see [`metric_costs`]): a profile under normalized
/// costing options (without the evaluation time), with or without the paths
/// R5 opens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MetricKey {
    profile: MobilityProfile,
    costing: RouteCostingOptions,
    /// Every path R5 can open, at its package minimum factor: the metric of
    /// R5 columns, whatever classes and widths they open.
    paths: bool,
}

impl ColumnKey {
    fn metric(&self) -> MetricKey {
        MetricKey {
            profile: self.profile,
            costing: self.costing,
            paths: self.sar.is_some_and(|sar| sar.vehicle_on_paths.is_some()),
        }
    }
}

#[allow(deprecated)]
pub(super) fn canonical(profile: MobilityProfile) -> MobilityProfile {
    match profile {
        MobilityProfile::Default => MobilityProfile::Wheeled,
        other => other,
    }
}

/// The profile whose stored column bounds a derived column of `profile`.
pub(super) fn bound_profile(profile: MobilityProfile) -> MobilityProfile {
    match canonical(profile) {
        MobilityProfile::OnFoot | MobilityProfile::Legged => MobilityProfile::OnFoot,
        _ => MobilityProfile::Wheeled,
    }
}

impl RoutingPackage {
    /// Whether the stored column of `profile`, if there is one, holds what
    /// the profile costs under default options: not in a package of an older
    /// costing model, nor for a walking profile in one with elevation, whose
    /// stored costs are flat (see the module docs).
    pub(crate) fn stored_costs_hold(&self, profile: MobilityProfile) -> bool {
        let walks = matches!(profile, MobilityProfile::OnFoot | MobilityProfile::Legged);
        !self.recost && !(walks && self.has_elevation())
    }

    /// The cost column for `profile` under `costing` (and the destination-only
    /// policy): the stored column when the options are the defaults it was
    /// built with (and they are what the profile costs, see
    /// [`Self::stored_costs_hold`]), else a derived column from the LRU, derived on a miss.
    /// Every profile and option set has a column.
    #[cfg(test)]
    pub(crate) fn request_column(
        &self,
        profile: MobilityProfile,
        costing: &RouteCostingOptions,
        allow_destination_only: bool,
    ) -> ColumnHandle {
        self.request_column_sar(profile, costing, allow_destination_only, None)
    }

    /// [`Self::request_column`] for a request whose SAR relaxations open
    /// edges the profile may not legally use (`sar`, R1 and R2): always a
    /// derived column, keyed by them too.
    pub(crate) fn request_column_sar(
        &self,
        profile: MobilityProfile,
        costing: &RouteCostingOptions,
        allow_destination_only: bool,
        sar: Option<SarEdgeRelaxations>,
    ) -> ColumnHandle {
        let view = self.view();
        let mut costing = costing.normalized();
        // Conditional tags are the request's sparse overrides, not the
        // column's: requests at different times share one column.
        costing.conditional_restriction_eval_at_ms = None;
        costing.conditional_restriction_utc_offset_s = 0;
        let key = ColumnKey {
            profile: canonical(profile),
            costing,
            allow_destination_only,
            sar,
        };
        if allow_destination_only
            && sar.is_none()
            && self.stored_costs_hold(profile)
            && costing == RouteCostingOptions::default().normalized()
            && let Some(column) = self.file().column_for(profile)
        {
            return ColumnHandle::Stored {
                column,
                heuristic_cost_per_m: self.file().heuristic_cost_per_m(profile),
                junction: JunctionDelay::for_profile(profile),
            };
        }
        if let Some(column) = self.derived_columns.get(&key) {
            return ColumnHandle::Derived(column);
        }
        let turn = self.derived_columns.builds.turn(key);
        if turn.is_some()
            && let Some(column) = self.derived_columns.get(&key)
        {
            return ColumnHandle::Derived(column);
        }
        #[cfg(test)]
        self.derived_columns.derived.fetch_add(1, Ordering::Relaxed);
        // The strict column of a stored column's options is that column
        // without its destination-only edges: the costing differs only in
        // denying them.
        let masked = (!allow_destination_only
            && sar.is_none()
            && self.stored_costs_hold(profile)
            && costing == RouteCostingOptions::default().normalized())
        .then(|| self.file().column_for(profile))
        .flatten();
        let bound_column = self.file().column_for(bound_profile(profile));
        // The profile's own stored column, of this build's costing model,
        // when it is also the bounding one: its costs are the profile's under
        // default options (without slopes, which only add to them), which the
        // costing algebra relates to `key`'s.
        let own = (!self.recost && sar.is_none())
            .then(|| self.file().column_for(profile))
            .flatten()
            .filter(|column| Some(*column) == bound_column)
            .map(|column| OwnColumn {
                column,
                heuristic_cost_per_m: self.file().heuristic_cost_per_m(profile),
            });
        let slopes = !self.recost
            && WALKING_PROFILES.contains(&profile)
            && view.cch.is_some()
            && CchPotentials::bounds_slopes(&view);
        let derived =
            build_shared(|| derive_column_from(&view, key, bound_column, masked, own, slopes));
        if crate::debug::trace() {
            eprintln!(
                "compact: derived {:?} column in {:.1} ms (potentials {:?}, k={:.4})",
                key.profile, derived.build_ms, derived.potential, derived.heuristic_cost_per_m
            );
        }
        ColumnHandle::Derived(self.derived_columns.insert(key, Arc::new(derived)))
    }

    /// Diagnostics for parity harnesses: derives the column for `profile`
    /// under `costing` from the attribute sections (bypassing the cache and
    /// the stored columns) and reports its build time, how CCH potentials
    /// bound it and, when the profile has a stored column for these options, how many
    /// edges' f32 cost or duration bits differ from it.
    #[doc(hidden)]
    pub fn derived_column_probe(
        &self,
        profile: MobilityProfile,
        costing: &RouteCostingOptions,
    ) -> Option<DerivedColumnProbe> {
        let view = self.view();
        let key = ColumnKey {
            profile: canonical(profile),
            costing: costing.normalized(),
            allow_destination_only: true,
            sar: None,
        };
        let derived = derive_column(&view, key, self.file().column_for(bound_profile(profile)));
        let stored = (key.costing == RouteCostingOptions::default().normalized()
            && self.stored_costs_hold(profile))
        .then(|| self.file().column_for(profile))
        .flatten()
        .map(|column| {
            let range = column * view.edge_count..(column + 1) * view.edge_count;
            let durations = view.edge_durations(column);
            let (cost, duration) = derived.owned_values();
            let differs = |edge: usize, stored: f32, derived: &[f32]| {
                usize::from(stored.to_bits() != derived[edge].to_bits())
            };
            view.edge_cost[range]
                .iter()
                .enumerate()
                .map(|(edge, stored)| {
                    differs(edge, *stored, cost) + differs(edge, durations.get(edge), duration)
                })
                .sum()
        });
        Some(DerivedColumnProbe {
            build_ms: derived.build_ms,
            potential_factor: derived.potential.map(|(_, factor)| factor),
            own_metric: matches!(derived.potential, Some((PotentialBase::Metric(_), _))),
            heuristic_cost_per_m: derived.heuristic_cost_per_m,
            usable_edge_count: derived
                .owned_values()
                .0
                .iter()
                .filter(|cost| cost.is_finite())
                .count(),
            stored_mismatch_count: stored,
        })
    }
}

/// See [`RoutingPackage::derived_column_probe`].
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct DerivedColumnProbe {
    pub build_ms: f64,
    /// The factor CCH potentials are scaled by for the column (`None`: they
    /// cannot bound it).
    pub potential_factor: Option<f64>,
    /// Whether the potentials are of the profile's own metric (else of the
    /// stored column's).
    pub own_metric: bool,
    pub heuristic_cost_per_m: f64,
    pub usable_edge_count: usize,
    /// Cost or duration values differing from the stored column (default
    /// options on a profile with a stored column only).
    pub stored_mismatch_count: Option<usize>,
}

impl SearchGraph<'_> {
    /// The costing inputs of `edge` from the attribute sections, as seen by
    /// `profile` (whose mode mask is `profile_mask`), without its conditional
    /// tags (edges carrying them are listed in `conditional_edges`; see
    /// [`Self::conditional_restrictions`]).
    #[inline]
    pub(crate) fn cost_inputs(
        &self,
        edge: u32,
        profile_bit: u16,
        profile_mask: wayfarer_package::ModeMask,
    ) -> EdgeCostInputs<'static> {
        let index = edge as usize;
        let attrs = if profile_mask
            & (wayfarer_package::MobilityMode::BICYCLE | wayfarer_package::MobilityMode::TRUCK)
            != 0
        {
            self.profile_attrs(index)
        } else {
            Default::default()
        };
        wayfarer_costing::slopes::cost_inputs(self, edge, profile_bit, profile_mask, attrs)
            .with_elevation(
                if profile_mask
                    & (wayfarer_package::MobilityMode::BICYCLE
                        | wayfarer_package::MobilityMode::TRUCK
                        | wayfarer_package::MobilityMode::ON_FOOT
                        | wayfarer_package::MobilityMode::LEGGED)
                    != 0
                {
                    self.edge_elevation(index)
                } else {
                    None
                },
            )
    }

    /// The request's costing of `edge` from the package's raw costing inputs,
    /// conditional tags included: exactly the costing of the road graph's
    /// record under `policy` (for a profile with `profile_bit` and mode mask
    /// `profile_mask`).
    pub(crate) fn edge_cost_decision(
        &self,
        policy: &CostingPolicy<'_>,
        edge: u32,
        profile_bit: u16,
        profile_mask: wayfarer_package::ModeMask,
    ) -> EdgeCostDecision {
        let conditional = if self.conditional_edges.binary_search(&edge).is_ok() {
            self.conditional_restrictions(self.edge_shared_info[edge as usize])
        } else {
            Vec::new()
        };
        let mut inputs: EdgeCostInputs<'_> = self.cost_inputs(edge, profile_bit, profile_mask);
        inputs.conditional_restrictions = &conditional;
        policy.edge_cost_inputs(&inputs)
    }
}

#[derive(Clone, Copy)]
struct ColumnStats {
    /// min derived / stored over edges usable in the derived column.
    stored_ratio: f64,
    /// Every edge usable in the derived column is usable in the stored
    /// column.
    stored_subset: bool,
    /// min cost per metre of span.
    cost_per_m: f64,
}

impl ColumnStats {
    const IDENTITY: Self = Self {
        stored_ratio: f64::INFINITY,
        stored_subset: true,
        cost_per_m: f64::INFINITY,
    };

    fn merge(self, other: Self) -> Self {
        Self {
            stored_ratio: self.stored_ratio.min(other.stored_ratio),
            stored_subset: self.stored_subset && other.stored_subset,
            cost_per_m: self.cost_per_m.min(other.cost_per_m),
        }
    }
}

/// A column costed edge by edge, with its bounds from a scan of every edge
/// (see [`derive_column_from`]).
pub(super) fn derive_column(
    view: &SearchGraph<'_>,
    key: ColumnKey,
    bound_column: Option<usize>,
) -> DerivedColumn {
    derive_column_from(view, key, bound_column, None, None, false)
}

/// A profile's stored column when it is also the column bounding the
/// profile's derived columns, and of this build's costing model: its costs
/// are the profile's under default options (for a walking profile in a
/// package with elevation, before slopes, which only add to them).
#[derive(Clone, Copy)]
pub(super) struct OwnColumn {
    pub(super) column: usize,
    /// Its straight-line factor.
    pub(super) heuristic_cost_per_m: f64,
}

/// The least ratio of an edge's cost under `costing` to its cost under the
/// default options, for the same profile, over every edge either can use
/// (`costing` normalized, no SAR relaxations): `None` when an option it
/// sets can lower a cost by a factor the options alone don't bound (speed
/// preferences, fixed and top speeds, emergency overrides, a conditional
/// evaluation time).
///
/// Edge costs are products of factors (`RouteCostBreakdown::
/// edge_cost_without_turn`). Against the defaults, the avoid options, the
/// destination-only penalty and `allow_ford` only raise factors or close
/// edges, `prefer_paved` lowers the paved surface factor to `1 - 0.08 p`,
/// and `prefer_known_route_refs` lowers the route-ref factor to
/// `1 - 0.25 q`; the duration doesn't change. Every option is named here,
/// so a new one doesn't compile until it is placed.
pub(crate) fn least_cost_ratio(costing: &RouteCostingOptions) -> Option<f64> {
    let RouteCostingOptions {
        avoid_tracks: _,
        avoid_paths: _,
        avoid_motorways: _,
        avoid_destination_only: _,
        allow_ford: _,
        avoid_tolls: _,
        avoid_ferries: _,
        avoid_gates: _,
        avoid_access_restricted: _,
        prefer_paved,
        prefer_known_route_refs,
        emergency_override_strength,
        speed_preference,
        fixed_speed_kph,
        top_speed_kph,
        conditional_restriction_eval_at_ms,
        // Only shifts the evaluation time, which already returns `None`.
        conditional_restriction_utc_offset_s: _,
        // A bicycle's speed and road preference, and a truck's limits,
        // are not bounded by the algebra above.
        bicycle,
        truck,
    } = *costing;
    let defaults = RouteCostingOptions::default().normalized();
    if bicycle != defaults.bicycle
        || truck != defaults.truck
        || emergency_override_strength != defaults.emergency_override_strength
        || speed_preference != defaults.speed_preference
        || fixed_speed_kph != defaults.fixed_speed_kph
        || top_speed_kph != defaults.top_speed_kph
        || conditional_restriction_eval_at_ms.is_some()
    {
        return None;
    }
    let paved = wayfarer_costing::prefer_paved_surface_factor(
        wayfarer_costing::SurfaceCostClass::Paved,
        costing,
    );
    let route_refs = 1.0 - wayfarer_costing::bounded(prefer_known_route_refs) * 0.25;
    debug_assert!(prefer_paved >= 0.0);
    Some(paved.min(1.0) * route_refs)
}

/// [`derive_column`]; with `masked`, a stored column that has `key`'s
/// costing except for allowing destination-only edges, which `key` does not:
/// the column is then that column with its destination-only edges unusable,
/// without costing every edge again.
///
/// With `own` (the profile's stored column, which also bounds the column),
/// a masked column or one whose costs [`least_cost_ratio`] relates to the
/// stored ones is not scanned at all: its potential factor and
/// straight-line factor follow from that ratio, it can use only edges the
/// stored column can (so it walks with the stored column's piece kinds),
/// and its values are read a page at a time, costed on first read. A first
/// request on it then costs only the pages its searches touch.
///
/// With `slopes`, a walking profile's column is bounded by its default costs
/// with slopes on them ([`PotentialBase::Slopes`]), not by its stored, flat
/// ones.
pub(super) fn derive_column_from(
    view: &SearchGraph<'_>,
    key: ColumnKey,
    bound_column: Option<usize>,
    masked: Option<usize>,
    own: Option<OwnColumn>,
    slopes: bool,
) -> DerivedColumn {
    let started = crate::clock::Stopwatch::start();
    let quick = match (masked, own) {
        (Some(column), Some(own)) if own.column == column => Some((1.0, own)),
        (None, Some(own)) if key.sar.is_none() => least_cost_ratio(&key.costing)
            .filter(|ratio| ratio * FACTOR_MARGIN >= OWN_METRIC_BELOW_FACTOR || view.cch.is_none())
            .map(|ratio| (ratio, own)),
        _ => None,
    };
    if let Some((ratio, own)) = quick {
        // The default options unmasked: the stored costs, or slopes on them,
        // which multiply an edge's time by at least 1 before the rounding
        // both share. No edge costs less than the stored column's, so its
        // bounds hold unscaled.
        let exact = masked.is_none() && key.costing == RouteCostingOptions::default().normalized();
        let factor = if exact { 1.0 } else { ratio * FACTOR_MARGIN };
        let (values, heuristic_cost_per_m) = match masked {
            // The stored costs on fewer edges: the stored factor holds.
            Some(column) => (
                DerivedValues::Masked {
                    column,
                    blocked: PagedMask::new(view.edge_count),
                },
                own.heuristic_cost_per_m,
            ),
            None => (
                DerivedValues::Paged(Box::new(PagedValues::new(key, view.edge_count))),
                own.heuristic_cost_per_m * factor,
            ),
        };
        return DerivedColumn {
            values,
            heuristic_cost_per_m,
            junction: JunctionDelay::for_profile(key.profile),
            build_ms: started.elapsed_ms(),
            marks: view
                .piece_kinds
                .column(own.column)
                .map(|_| ColumnMarks::Stored(own.column)),
            potential: Some((
                if slopes {
                    PotentialBase::Slopes(key.profile)
                } else {
                    PotentialBase::Stored(own.column)
                },
                factor,
            )),
            #[cfg(feature = "experimental-regions")]
            floor: (factor == 1.0).then_some(own.column),
        };
    }
    let options = RouteOptions {
        costing: key.costing,
        ..RouteOptions::default()
    };
    let policy = CostingPolicy::with_destination_only_policy(
        key.profile,
        &options,
        key.allow_destination_only,
    )
    .with_sar_relaxations(key.sar);
    let bit = view.profile_bit(key.profile);
    let mask = key.profile.mobility_mode_mask();
    let edge_count = view.edge_count;
    const CHUNK: usize = 1 << 14;
    debug_assert!(
        masked.is_none()
            || (!key.allow_destination_only
                && key.sar.is_none()
                && key.costing.conditional_restriction_eval_at_ms.is_none())
    );
    let values = match masked {
        // The stored column, with its destination-only edges blocked: one
        // bit per edge instead of a copy of its costs and durations.
        Some(column) => DerivedValues::Masked {
            column,
            blocked: PagedMask::new(edge_count),
        },
        None => {
            let mut cost = vec![f32::INFINITY; edge_count];
            let mut duration = vec![f32::INFINITY; edge_count];
            cost.par_chunks_mut(CHUNK)
                .zip(duration.par_chunks_mut(CHUNK))
                .enumerate()
                .for_each(|(chunk, (costs, durations))| {
                    let first = chunk * CHUNK;
                    for (offset, (cost, duration)) in costs.iter_mut().zip(durations).enumerate() {
                        let inputs = view.cost_inputs((first + offset) as u32, bit, mask);
                        if let EdgeCostDecision::Allowed(costed) = policy.edge_cost_inputs(&inputs)
                        {
                            *cost = costed.cost as f32;
                            *duration = costed.duration_s as f32;
                        }
                    }
                });
            if key.costing.conditional_restriction_eval_at_ms.is_some() {
                for edge in view.conditional_edges {
                    let (edge_cost, edge_duration) =
                        match view.edge_cost_decision(&policy, *edge, bit, mask) {
                            EdgeCostDecision::Allowed(costed) => {
                                (costed.cost as f32, costed.duration_s as f32)
                            }
                            _ => (f32::INFINITY, f32::INFINITY),
                        };
                    cost[*edge as usize] = edge_cost;
                    duration[*edge as usize] = edge_duration;
                }
            }
            DerivedValues::Owned { cost, duration }
        }
    };
    let mut derived = DerivedColumn {
        values,
        heuristic_cost_per_m: 0.0,
        junction: JunctionDelay::for_profile(key.profile),
        build_ms: 0.0,
        marks: None,
        potential: None,
        #[cfg(feature = "experimental-regions")]
        floor: None,
    };
    let column = derived.column(view);

    // What may bound the column: its profile's default costs with slopes, or
    // a stored column. A profile without a stored column (Legged) has its
    // own metric below, with slopes on it, and only falls back to the other.
    let base = if slopes && view.profiles.column(key.profile).is_some() {
        Some(PotentialBase::Slopes(key.profile))
    } else {
        bound_column.map(PotentialBase::Stored)
    };
    let base_costs = match base {
        Some(PotentialBase::Slopes(profile)) => {
            Some(MetricCosts::Walking(WalkingCosts::new(view, profile)))
        }
        Some(PotentialBase::Stored(column)) => Some(MetricCosts::Stored(
            &view.edge_cost[column * edge_count..(column + 1) * edge_count],
        )),
        _ => None,
    };
    let stats = (0..edge_count.div_ceil(CHUNK))
        .into_par_iter()
        .map(|chunk| {
            let mut stats = ColumnStats::IDENTITY;
            for edge in chunk * CHUNK..((chunk + 1) * CHUNK).min(edge_count) {
                let cost = column.cost(edge as u32);
                if !cost.is_finite() {
                    continue;
                }
                let cost = f64::from(cost);
                if let Some(base) = &base_costs {
                    let stored = f64::from(base.cost(edge as u32));
                    if !stored.is_finite() {
                        stats.stored_subset = false;
                    } else if stored > 0.0 {
                        stats.stored_ratio = stats.stored_ratio.min(cost / stored);
                    }
                }
                let span = f64::from(view.edge_length[edge]).max(chord_m(
                    view.xyz(view.edge_source(edge)),
                    view.xyz(view.edge_target(edge)),
                ));
                if span > 0.0 {
                    stats.cost_per_m = stats.cost_per_m.min(cost / span);
                }
            }
            stats
        })
        .reduce(|| ColumnStats::IDENTITY, ColumnStats::merge);

    // Same rule as the stored columns' factor (see `build_package`).
    let heuristic_cost_per_m = if stats.cost_per_m.is_finite() {
        stats.cost_per_m * 0.999
    } else {
        0.0
    };
    // The base bounds this column through its CCH potentials when it
    // can use every edge this one can, scaled by the least cost ratio.
    let potential = base
        .filter(|_| stats.stored_subset)
        .map(|base| {
            let factor = if stats.stored_ratio.is_finite() {
                stats.stored_ratio * FACTOR_MARGIN
            } else {
                1.0
            };
            (base, factor)
        })
        .filter(|(_, factor)| *factor > 0.0);
    // Where the stored column bounds it poorly (scaled below
    // `OWN_METRIC_BELOW_FACTOR`: Emergency, Tracked) or not at all (SAR
    // relaxations open edges it cannot use), the profile's own metric does,
    // when the package has potentials to customize it with.
    let potential = match potential {
        Some((base, factor)) if factor >= OWN_METRIC_BELOW_FACTOR => Some((base, factor)),
        stored if view.cch.is_some() => {
            let metric = key.metric();
            let costs = metric_costs(view, metric);
            own_metric_factor(column, &costs)
                .map(|factor| (PotentialBase::Metric(metric), factor))
                .filter(|(_, own)| stored.is_none_or(|(_, factor)| *own > factor))
                .or(stored)
        }
        stored => stored,
    };
    let marks = bound_column.and_then(|bound| ColumnMarks::new(view, column, bound));
    derived.potential = potential;
    derived.heuristic_cost_per_m = heuristic_cost_per_m;
    derived.marks = marks;
    derived.build_ms = started.elapsed_ms();
    derived
}

/// The factor scaling a metric's costs (`metric`) below a column's
/// (`cost`): the least ratio over the edges the column can use, with a
/// margin; `None` when the column can use an edge the metric cannot.
fn own_metric_factor(column: CostColumn<'_>, metric: &[f32]) -> Option<f64> {
    let (ratio, subset) = metric
        .par_iter()
        .enumerate()
        .map(|(edge, base)| {
            let cost = &column.cost(edge as u32);
            if !cost.is_finite() {
                (f64::INFINITY, true)
            } else if !base.is_finite() {
                (f64::INFINITY, false)
            } else if *base > 0.0 {
                (f64::from(*cost) / f64::from(*base), true)
            } else {
                (f64::INFINITY, true)
            }
        })
        .reduce(|| (f64::INFINITY, true), |a, b| (a.0.min(b.0), a.1 && b.1));
    let factor = if ratio.is_finite() {
        ratio * FACTOR_MARGIN
    } else {
        1.0
    };
    (subset && factor > 0.0).then_some(factor)
}

/// The SAR relaxations of a metric (see [`metric_costs`]): R1 with every
/// denying value and R2, at the package's minimum factors, for a vehicle
/// profile; and for an R5 metric, every path
/// class at every width at R5's minimum factor, so that any R5 column costs
/// each edge at least this. Without the paths, R5 stays out.
fn metric_policy_sar(view: &SearchGraph<'_>, metric: MetricKey) -> Option<SarEdgeRelaxations> {
    let sar = view.sar;
    let profile = metric.profile;
    (bound_profile(profile) == MobilityProfile::Wheeled).then(|| SarEdgeRelaxations {
        legal_access: Some((
            LegalValue::ALL
                .into_iter()
                .filter(|value| value.denies())
                .fold(0u16, |bits, value| bits | value.bit()),
            sar.legal_access_min_factor,
        )),
        wrong_way: Some(sar.wrong_way_min_factor),
        vehicle_on_paths: metric.paths.then(|| SarPathRelaxation {
            classes: SarPathClass::ALL
                .into_iter()
                .fold(0, |bits, class| bits | class.bit()),
            widths: SarPathRelaxation::width_bits(0.0, true),
            factor: sar.vehicle_on_paths_min_factor,
        }),
    })
}

/// A profile's own metric, whose CCH potentials bound its derived columns
/// where the stored column bounds them poorly or not at all: the profile's
/// costs under its options with destination-only edges allowed,
/// and, for a vehicle profile, every edge the
/// SAR relaxations R1 and R2 can open at its cost times their package
/// minimum factors (and for an R5 metric every path too, at R5's). Every
/// column of the profile and options costs each edge at least this.
pub(crate) fn metric_costs(view: &SearchGraph<'_>, metric: MetricKey) -> Vec<f32> {
    let options = RouteOptions {
        costing: metric.costing,
        ..RouteOptions::default()
    };
    let policy = CostingPolicy::with_destination_only_policy(metric.profile, &options, true)
        .with_sar_relaxations(metric_policy_sar(view, metric));
    let bit = view.profile_bit(metric.profile);
    let mask = metric.profile.mobility_mode_mask();
    (0..view.edge_count as u32)
        .into_par_iter()
        .map(
            |edge| match policy.edge_cost_inputs(&view.cost_inputs(edge, bit, mask)) {
                EdgeCostDecision::Allowed(costed) => costed.cost as f32,
                _ => f32::INFINITY,
            },
        )
        .collect()
}
