//! The routing package (`routing.mrt`): one flat, fixed-layout,
//! memory-mappable file holding everything a route, matrix or isochrone
//! request reads.
//!
//! The compiler writes it straight from the in-memory `RoadGraph`
//! (`build.rs`): global dense node and edge indexes, CSR adjacency in spatial
//! (Hilbert) order, per-profile edge costs and durations precomputed with the
//! costing policy for default options, the raw costing inputs every other
//! option set is derived from (`columns.rs`), restrictions, the CCH order, edge
//! shapes, and the request sections endpoint correlation and route legs read
//! (`request.rs`). Queries read it in place and decode nothing per request.
//!
//! # Layout
//!
//! A 256-byte header, a section table (offset, length and blake3 hash of
//! every section), then the sections, each aligned to 64 bytes and padded
//! with zeros. The header's *root checksum* is the blake3 hash of the header
//! (with that field zeroed) and the section table; since the table carries
//! every section's hash, the root checksum covers every byte of the file.
//! It doubles as the package's dataset hash.
//!
//! Format 3 (a draft, written only when a compile asks for it; see
//! `docs/design/format-3.md`) tags each table entry with a section id,
//! flags (REQUIRED, IDENTITY) and an element size, puts the table after the
//! sections, implies edge, node and shared-info ids and keeps the scalars
//! queries read in `PackageParams`. Its dataset hash is the identity hash
//! over the header and the IDENTITY entries; the root checksum is its content
//! hash.
//!
//! [`RoutingPackage::open`] checks the header, the root checksum over the
//! header and table, and the sections' bounds and structure; it never hashes
//! the sections themselves. [`RoutingPackage::verify`] re-hashes every
//! section (an install-time check for packages shipped over poor links).

pub(crate) mod cch;
pub(crate) mod columns;
pub(crate) mod destination;
pub(crate) mod paged;
pub(crate) mod restrictions;
pub(crate) mod search;
#[cfg(test)]
mod tests;
pub(crate) mod turn_cch;
pub(crate) mod turn_matrix;

use std::ops::Deref;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::types::MobilityProfile;
pub(crate) use search::SearchState;
pub(crate) use wayfarer_package::format::*;

/// Complex-restriction automata a package may build: one per slot bit of a
/// u16 mask.
const AUTOMATA_SLOTS: usize = 16;
pub use wayfarer_package::format::{
    PackageBytes, PackageCounts, PackageQuality, PackageQualityStatus, PackageSource,
    PackageValidation, ROUTING_PACKAGE_FORMAT_VERSION, RoutingPackageError, RoutingPackageMetadata,
    RoutingPackageSection, RoutingPackageVerification, ValidationMode,
};

/// How much memory a package keeps for queries. Desktop keeps a search state
/// per core (at least four) and runs matrix cells on every core; mobile
/// keeps what a request needs and bounds what it keeps between requests by
/// a memory budget (64 MiB, see [`RoutingPackage::set_memory_budget`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RoutePackageMemoryProfile {
    #[default]
    Desktop,
    Mobile,
}

impl RoutePackageMemoryProfile {
    /// Search states kept between requests (each holds the per-edge and
    /// per-node slots of the parts of the graph its searches reached, up to
    /// a limit per profile): one per matrix thread, so a matrix allocates its
    /// states once rather than per cell or row.
    pub fn pooled_search_states(self) -> usize {
        match self {
            Self::Desktop => rayon::current_num_threads().max(4),
            Self::Mobile => self.matrix_threads().unwrap_or(1),
        }
    }

    /// Bytes of per-edge and per-node search slots a pooled search state
    /// keeps between requests. A search allocates the slots of the parts of
    /// the graph it reaches (pages of 1,024 ids); a returned state holding
    /// more than this frees them all, so a large isochrone or matrix does
    /// not keep graph-sized memory per pooled state.
    pub(crate) fn kept_search_page_bytes(self) -> usize {
        match self {
            Self::Desktop => 64 << 20,
            Self::Mobile => 8 << 20,
        }
    }

    /// Whether search states of a package of `node_count` nodes page their
    /// CCH potential slots as well. Dense they cost 4 bytes per node in each
    /// of a state's (two to four) potential scratches for as long as the
    /// state is pooled; paged they cost a few percent of a drive's time.
    /// Desktop keeps them dense up to 4 Mi nodes (16 MiB per scratch).
    pub(crate) fn paged_potential_slots(self, node_count: usize) -> bool {
        const DENSE_MAX_NODES: usize = 4 << 20;
        self == Self::Mobile || node_count > DENSE_MAX_NODES
    }

    /// Derived cost columns kept in the LRU (up to 8 bytes per edge each:
    /// a paged column holds only the pages read). Mobile bounds them by its
    /// memory budget ([`Self::default_memory_budget`]) rather than by count.
    pub fn derived_column_capacity(self) -> usize {
        6
    }

    /// Whether the CCH potentials keep the arrays only customization reads
    /// (about 45 bytes per node on a regional package: downward arcs,
    /// levels and an arc per edge) once their metrics are customized. Mobile
    /// drops them after each customization and builds them again for the
    /// next (a column's first search, or a costing's own metric), which
    /// takes about a third of the topology's build.
    pub(crate) fn keeps_customization_arrays(self) -> bool {
        self == Self::Desktop
    }

    /// The dirty memory a package keeps between requests by default (see
    /// [`RoutingPackage::set_memory_budget`]): unbounded on desktop, 64 MiB
    /// on mobile.
    pub fn default_memory_budget(self) -> Option<usize> {
        match self {
            Self::Desktop => None,
            Self::Mobile => Some(64 << 20),
        }
    }

    /// The memory a matrix may take at most to prepare turn potentials for
    /// itself by default (see
    /// [`RoutingPackage::set_matrix_preparation_limit`]): 2 GiB on desktop,
    /// enough for about 5 million edges (a region or a small country), and
    /// none on mobile.
    pub fn default_matrix_preparation_limit(self) -> usize {
        match self {
            Self::Desktop => 2 << 30,
            Self::Mobile => 0,
        }
    }

    /// Threads a matrix searches its cells on; `None` uses as many as rayon's
    /// global pool, in a pool the process's packages share (or the rayon
    /// pool the caller runs in, if any).
    pub fn matrix_threads(self) -> Option<usize> {
        match self {
            Self::Desktop => None,
            Self::Mobile => Some(2),
        }
    }
}

/// The memory a package holds for queries beside its mapped file, which
/// the system reclaims on its own (clean pages). These are dirty: an app is
/// charged for them until the package drops them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutePackageMemoryStats {
    /// What is kept between requests at most (`None`: unbounded); see
    /// [`RoutingPackage::set_memory_budget`].
    pub budget_bytes: Option<usize>,
    /// The sum of the parts below.
    pub total_bytes: usize,
    /// What the budget bounds: the total less `potential_bytes`.
    pub budgeted_bytes: usize,
    /// Per-edge, per-node and per-rank slot pages of the pooled search
    /// states.
    pub search_state_bytes: usize,
    /// Derived cost columns kept: every edge's costs for a column costed up
    /// front, the pages read so far for a paged one.
    pub derived_column_bytes: usize,
    /// Profiles' own metrics kept for CCH potentials: their costs and
    /// customized weights.
    pub own_metric_bytes: usize,
    /// The CCH topology and the stored columns' metrics held in memory (not
    /// mapped from the package): every search needs them, so they are
    /// never dropped and the budget doesn't count them.
    pub potential_bytes: usize,
    /// Destination-only pockets walked so far.
    pub pocket_bytes: usize,
    /// Matrix targets searched on the turn CCH, kept for later matrices
    /// towards them (see [`RoutingPackage::prepare_turn_potentials`]).
    pub matrix_target_bytes: usize,
    /// The turn potentials matrices prepared for themselves (see
    /// [`RoutingPackage::set_matrix_preparation_limit`]).
    pub matrix_turn_bytes: usize,
}

/// A warm-up started by [`RoutingPackage::warm_up_in_background`]. Dropping
/// it lets the warm-up run on to its end.
#[derive(Debug)]
pub struct WarmUp {
    thread: std::thread::JoinHandle<()>,
}

impl WarmUp {
    /// Whether the warm-up has ended.
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Waits for the warm-up to end.
    pub fn wait(self) {
        let _ = self.thread.join();
    }
}

/// A routing package opened for queries: the validated file plus the
/// query-time state the engine keeps per package (pooled search states,
/// derived cost columns, complex-restriction automata, the matrix thread
/// pool). Cheap to share behind an `Arc`; derefs to the file.
pub struct RoutingPackage {
    file: PackageFile,
    memory: RoutePackageMemoryProfile,
    state_pool: Mutex<Vec<SearchState>>,
    derived_columns: columns::DerivedColumnCache,
    /// Per profile slot (by its bit), built on first use (see
    /// `restrictions`).
    complex_automata: [OnceLock<restrictions::ComplexAutomata>; AUTOMATA_SLOTS],
    /// The matrix thread pool of a bounded memory profile, built on first use.
    matrix_pool: OnceLock<Option<rayon::ThreadPool>>,
    /// The package's stored costs are of an older costing model: every
    /// request is costed from its stored costing inputs with this build's
    /// model (derived columns), never from the stored columns.
    recost: bool,
    /// Per profile slot, grouped on first use (see `destination`).
    destination_pockets: [OnceLock<destination::DestinationPockets>; PROFILE_SLOTS],
    /// The bicycle and truck profiles' attributes per attribute class,
    /// decoded on the first derived column that reads them.
    profile_attrs: OnceLock<ProfileAttrTable>,
    /// CCH lower-bound potentials, built on first use (or by
    /// [`RoutingPackage::prepare_potentials`]).
    cch: cch::CchCache,
    /// Edge-based (turn) CCH potentials, built by
    /// [`RoutingPackage::prepare_turn_potentials`].
    turn_cch: turn_cch::TurnCache,
    /// The turn potentials matrices built for themselves.
    pub(crate) matrix_turns: turn_cch::MatrixTurns,
    /// See [`RoutingPackage::set_memory_budget`]; `usize::MAX`: unbounded.
    memory_budget: AtomicUsize,
}

impl std::fmt::Debug for RoutingPackage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoutingPackage")
            .field("file", &self.file)
            .field("memory", &self.memory)
            .finish()
    }
}

impl RoutingPackage {
    /// The package file underneath: its sections and layout. Internal (for
    /// the workspace's tests and harnesses); tools reading the format open it
    /// with `wayfarer_package` directly.
    #[doc(hidden)]
    pub fn file(&self) -> &PackageFile {
        &self.file
    }

    /// The package format version in the file's header.
    pub fn format_version(&self) -> u32 {
        self.file.format_version()
    }

    /// Node, edge and other element counts.
    pub fn counts(&self) -> PackageCounts {
        self.file.counts()
    }

    /// The package's dataset hash, in hex: what overlay sets and results
    /// bind to. In format 3 the identity hash, which adding or moving a
    /// section outside the identity keeps; in format 2 the root checksum.
    pub fn dataset_hash(&self) -> &str {
        self.file.dataset_hash()
    }

    /// The package's root checksum, in hex: covers every byte of the file.
    /// Equals [`Self::dataset_hash`] in format 2.
    pub fn content_hash(&self) -> &str {
        self.file.content_hash()
    }

    /// What the compiler recorded: graph id, country, costing model, quality,
    /// source extract.
    pub fn metadata(&self) -> &RoutingPackageMetadata {
        self.file.metadata()
    }

    pub fn graph_id(&self) -> &str {
        self.file.graph_id()
    }

    /// Whether the package stores costs for `profile`.
    pub fn supports_profile(&self, profile: crate::types::MobilityProfile) -> bool {
        self.file.supports_profile(profile)
    }

    /// The profile's bit in the package's masks; 0 without a slot.
    pub(crate) fn profile_bit(&self, profile: crate::types::MobilityProfile) -> u16 {
        self.file.profile_bit(profile)
    }

    /// The package's size in bytes.
    pub fn byte_len(&self) -> usize {
        self.file.byte_len()
    }

    /// Every section's name and size, for size reports.
    pub fn section_sizes(&self) -> Vec<(&'static str, usize)> {
        self.file.section_sizes()
    }

    /// Ready to route: nodes, edges, and some ground-mode edge.
    pub fn is_ready(&self) -> bool {
        self.file.is_ready()
    }
    /// The SAR relaxations requests may use on this package, with the
    /// least factors its bound metric allows
    /// (`RoutingPackageMetadata::sar`).
    pub fn sar_capability(&self) -> crate::sar::RouteSarCapability {
        crate::sar::RouteSarCapability::with_package_data(self.file.metadata().sar)
    }

    /// Whether the package stores elevation (the `elevation` group), which
    /// the bicycle's and truck's grade costing and hill options read.
    pub fn has_elevation(&self) -> bool {
        self.file.has_section(Section::SegmentElevation)
    }

    /// Opens a package with the desktop memory profile.
    pub fn open(path: &Path) -> Result<Self, RoutingPackageError> {
        Self::open_with_profile(path, RoutePackageMemoryProfile::Desktop)
    }

    /// Opens a package (see [`PackageFile::open`] for what is checked).
    pub fn open_with_profile(
        path: &Path,
        memory: RoutePackageMemoryProfile,
    ) -> Result<Self, RoutingPackageError> {
        Self::with_runtime(PackageFile::open(path)?, memory)
    }

    /// Opens a package with the checks `validation` names: a trust token
    /// from [`Self::verify`] of the same file skips the checks the verify
    /// ran (see [`PackageFile::open_with`]); [`Self::validation`] says
    /// which checks ran.
    pub fn open_with(
        path: &Path,
        memory: RoutePackageMemoryProfile,
        validation: &PackageValidation,
    ) -> Result<Self, RoutingPackageError> {
        Self::with_runtime(PackageFile::open_with(path, validation)?, memory)
    }

    /// [`Self::open_with`], with a matching trust token's checks of the
    /// sections left to [`Self::check_deferred`] (see
    /// [`PackageFile::open_deferred`]).
    pub fn open_deferred(
        path: &Path,
        memory: RoutePackageMemoryProfile,
        validation: &PackageValidation,
    ) -> Result<Self, RoutingPackageError> {
        Self::with_runtime(PackageFile::open_deferred(path, validation)?, memory)
    }

    /// Runs the checks [`Self::open_deferred`] left, once (see
    /// [`PackageFile::check_deferred`]).
    pub fn check_deferred(&self) -> Result<(), RoutingPackageError> {
        self.file.check_deferred()
    }

    /// The checks the open ran: every check, or a trusted open's.
    pub fn validation(&self) -> ValidationMode {
        self.file.validation()
    }

    /// Opens a package from `source`, a file or bytes held in memory (see
    /// [`PackageFile::open_source`] for what is checked): the one open for
    /// hosts whose packages are not always files, such as a browser.
    ///
    /// ```no_run
    /// use wayfarer::{
    ///     PackageBytes, PackageSource, PackageValidation, RoutePackageMemoryProfile,
    ///     RoutingPackage,
    /// };
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let fetched: Vec<u8> = std::fs::read("routing.mrt")?;
    /// let package = RoutingPackage::open_source(
    ///     PackageSource::Bytes(PackageBytes::copy_from_slice(&fetched)),
    ///     RoutePackageMemoryProfile::Mobile,
    ///     &PackageValidation::Full,
    /// )?;
    /// # let _ = package;
    /// # Ok(())
    /// # }
    /// ```
    pub fn open_source(
        source: PackageSource,
        memory: RoutePackageMemoryProfile,
        validation: &PackageValidation,
    ) -> Result<Self, RoutingPackageError> {
        Self::with_runtime(PackageFile::open_source(source, validation)?, memory)
    }

    /// Opens a package held in memory (desktop memory profile).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RoutingPackageError> {
        Self::with_runtime(
            PackageFile::from_bytes(bytes)?,
            RoutePackageMemoryProfile::Desktop,
        )
    }

    /// Checks a package file end to end (see [`PackageFile::verify`]), and
    /// that stored turn metrics are the ones its turns give.
    pub fn verify(path: &Path) -> Result<RoutingPackageVerification, RoutingPackageError> {
        let verified = PackageFile::verify(path)?;
        // The turn metrics count turn costs, which the package crate doesn't
        // know. What an open checks was just checked.
        let validation = verified
            .trust_token
            .clone()
            .map_or(PackageValidation::Full, PackageValidation::Trusted);
        wayfarer_costing::turns::check_stored(&PackageFile::open_with(path, &validation)?)?;
        Ok(verified)
    }

    /// Wraps an opened file with query-time state. A package of an older
    /// costing model is re-costed: its stored costing inputs (the same ones
    /// derived columns read) are costed with this build's model, so it routes
    /// as a recompiled package would, at the price of deriving each column
    /// once. A newer model is `TooNew`.
    fn with_runtime(
        file: PackageFile,
        memory: RoutePackageMemoryProfile,
    ) -> Result<Self, RoutingPackageError> {
        let model = file.metadata().costing_model_version;
        if model > wayfarer_costing::COSTING_MODEL_VERSION {
            return Err(RoutingPackageError::TooNew(format!(
                "costing model {model}, this build costs with model {}",
                wayfarer_costing::COSTING_MODEL_VERSION
            )));
        }
        Ok(Self {
            file,
            memory,
            state_pool: Mutex::new(Vec::new()),
            derived_columns: columns::DerivedColumnCache::with_capacity(
                memory.derived_column_capacity(),
            ),
            complex_automata: Default::default(),
            matrix_pool: OnceLock::new(),
            recost: model < wayfarer_costing::COSTING_MODEL_VERSION,
            destination_pockets: Default::default(),
            profile_attrs: OnceLock::new(),
            cch: cch::CchCache::new(memory.keeps_customization_arrays()),
            turn_cch: turn_cch::TurnCache::default(),
            matrix_turns: turn_cch::MatrixTurns::new(memory.default_matrix_preparation_limit()),
            memory_budget: AtomicUsize::new(memory.default_memory_budget().unwrap_or(usize::MAX)),
        })
    }

    /// Whether the package's stored costs are of an older costing model, so
    /// that requests are costed from its inputs instead (see `with_runtime`).
    pub fn is_recosted(&self) -> bool {
        self.recost
    }

    pub fn memory_profile(&self) -> RoutePackageMemoryProfile {
        self.memory
    }

    /// The dirty memory the package keeps between requests at most
    /// (`None`: unbounded). See [`Self::set_memory_budget`].
    pub fn memory_budget(&self) -> Option<usize> {
        match self.memory_budget.load(Ordering::Relaxed) {
            usize::MAX => None,
            budget => Some(budget),
        }
    }

    /// Bounds the dirty memory the package keeps between requests
    /// ([`Self::memory_stats`]); `None` lifts the bound. The memory
    /// profile sets the default ([`RoutePackageMemoryProfile::
    /// default_memory_budget`]).
    ///
    /// When a search ends over the budget, the package drops, until it is
    /// under or nothing is left to drop: the matrix targets kept for later
    /// matrices, the turn potentials matrices prepared for themselves, the
    /// pooled search states' slot pages, then derived columns and then
    /// profiles' own metrics, least recently used first, then the walked
    /// destination-only pockets.
    /// Requests that need them again build them again. A request that
    /// needs more than the budget still runs (the budget bounds what is
    /// kept, not what a request may use), and a search still using what is
    /// dropped keeps it until it ends. The CCH topology and stored metrics
    /// are neither counted nor dropped.
    pub fn set_memory_budget(&self, budget: Option<usize>) {
        self.memory_budget
            .store(budget.unwrap_or(usize::MAX), Ordering::Relaxed);
        self.enforce_memory_budget();
    }

    /// The memory a matrix may take at most to prepare turn potentials for
    /// itself, in bytes; see [`Self::set_matrix_preparation_limit`].
    pub fn matrix_preparation_limit(&self) -> usize {
        self.matrix_turns.limit.load(Ordering::Relaxed)
    }

    /// Bounds the memory a matrix may take to prepare turn potentials for
    /// itself. A matrix whose search takes longer than preparing them (some
    /// 10,000 drives or 2,000 walks across a region) does so if building
    /// them stays within the limit, about 420 bytes per edge of the package
    /// at the peak, and is answered from them many times faster. About half
    /// of that is kept for later matrices; it counts towards the memory
    /// budget ([`RoutePackageMemoryStats::matrix_turn_bytes`]). 0 leaves
    /// preparing to [`Self::prepare_turn_potentials`]. The cells are the
    /// same either way.
    pub fn set_matrix_preparation_limit(&self, bytes: usize) {
        self.matrix_turns.limit.store(bytes, Ordering::Relaxed);
    }

    /// The dirty memory the package holds for queries now, by part.
    pub fn memory_stats(&self) -> RoutePackageMemoryStats {
        let search_state_bytes = self.state_pool.lock().map_or(0, |pool| {
            pool.iter().map(SearchState::page_bytes).sum::<usize>()
        });
        let derived_column_bytes = self.derived_columns.value_bytes();
        let potentials = self.cch.built();
        let own_metric_bytes = potentials.map_or(0, |potentials| potentials.own_metric_bytes());
        let potential_bytes = potentials.map_or(0, |potentials| potentials.stats().heap_bytes);
        let pocket_bytes = self
            .destination_pockets
            .iter()
            .filter_map(OnceLock::get)
            .map(destination::DestinationPockets::heap_bytes)
            .sum::<usize>();
        let matrix_target_bytes = self
            .turn_cch
            .built()
            .map_or(0, |turns| turns.matrix_target_bytes());
        let matrix_turn_bytes = self.matrix_turns.heap_bytes();
        let budgeted_bytes = search_state_bytes
            + derived_column_bytes
            + own_metric_bytes
            + pocket_bytes
            + matrix_target_bytes
            + matrix_turn_bytes;
        RoutePackageMemoryStats {
            budget_bytes: self.memory_budget(),
            total_bytes: budgeted_bytes + potential_bytes,
            budgeted_bytes,
            search_state_bytes,
            derived_column_bytes,
            own_metric_bytes,
            potential_bytes,
            pocket_bytes,
            matrix_target_bytes,
            matrix_turn_bytes,
        }
    }

    /// Drops what the package keeps until it is within its memory budget
    /// (see [`Self::set_memory_budget`]).
    pub(crate) fn enforce_memory_budget(&self) {
        let Some(budget) = self.memory_budget() else {
            return;
        };
        let over = || self.memory_stats().budgeted_bytes > budget;
        if !over() {
            return;
        }
        if let Some(turns) = self.turn_cch.built() {
            turns.forget_matrix_targets();
            if !over() {
                return;
            }
        }
        self.matrix_turns.forget();
        if !over() {
            return;
        }
        if let Ok(mut pool) = self.state_pool.lock() {
            pool.iter_mut()
                .for_each(|state| state.release_pages_over(0));
        }
        while over() && self.derived_columns.evict_oldest() {}
        if let Some(potentials) = self.cch.built() {
            while over() && potentials.evict_own_metric() {}
        }
        if over() {
            self.destination_pockets
                .iter()
                .filter_map(OnceLock::get)
                .for_each(destination::DestinationPockets::forget);
        }
    }

    /// Does the work a default drive's first request would otherwise do,
    /// the largest part first: derives the cost column a default drive
    /// starts on and builds the potentials it uses (the topology and the
    /// drive column's metric; other columns' metrics are customized by their
    /// first search, or by [`Self::prepare_potentials`]), pools one search
    /// state, then faults the rest of the mapped file in. A service does
    /// this in the background after opening a source;
    /// [`Self::warm_up_in_background`] does it on a thread of its own.
    /// Returns the bytes touched.
    pub fn prefetch(&self) -> usize {
        // The strict column of a default drive (see `destination`), so that
        // it is not derived on the first request.
        let options = crate::types::RouteOptions::default();
        let wheeled = crate::types::MobilityProfile::Wheeled;
        let strict = self.confines_destination_only(&options, wheeled);
        self.request_column_sar(wheeled, &options.costing, !strict, None)
            .column(&self.view());
        let state = self.take_state();
        self.return_state(state);
        self.file.prefetch_pages()
    }

    /// Starts [`Self::prefetch`] on a thread of its own and returns at once:
    /// the opt-in warm-up for hosts that open a package and route soon
    /// after. A request that comes before it ends waits only for the part it
    /// needs that is still being built (the topology, a metric), and does
    /// the rest of its own work meanwhile. The thread holds the package
    /// until it ends, so closing the last handle early frees the package
    /// only then. `None` when the thread could not be started.
    pub fn warm_up_in_background(self: &std::sync::Arc<Self>) -> Option<WarmUp> {
        let package = self.clone();
        std::thread::Builder::new()
            .name("wayfarer-warm-up".into())
            .spawn(move || {
                package.prefetch();
            })
            .ok()
            .map(|thread| WarmUp { thread })
    }

    /// Builds the CCH lower-bound potentials route, matrix and overlay
    /// searches bound with, if the first search has not already: the
    /// topology of the package's stored node order and one metric per
    /// stored cost column (profiles' own metrics are customized on first
    /// use). Hosts call it, or [`Self::prefetch`], after opening a package
    /// so that the first request does not wait for it.
    ///
    /// Without it, searches build the topology on first use and each
    /// stored column's metric on the first search on that column, so a
    /// session that only drives never customizes the walking column.
    ///
    /// This takes about 0.23 s on a regional package (Małopolskie, 1.07 M
    /// nodes, on 4 threads) and holds the topology and metrics in memory
    /// (about 140 MB there, and about 110 MB with one column customized; on
    /// the Mobile profile, which drops the arrays only customization reads,
    /// about 91 MB). Every pooled search state that uses them
    /// allocates 8 bytes per node of scratch on first use (16 with discount
    /// gates; about 9 MB there). Later calls return at once. `None` when the
    /// package stores no node order (written without one) or the node graph
    /// is too large for the potentials' 31-bit arc ids: searches then bound
    /// with the straight line alone.
    pub fn prepare_potentials(&self) -> Option<cch::PotentialStats> {
        let sections = self.file.view();
        self.cch
            .prepare_all(&sections)
            .map(|potentials| potentials.stats())
    }

    /// Builds the edge-based (turn-expanded) CCH: a CCH over the package's
    /// directed edges whose arcs are turns, in an order derived from the
    /// stored node order. Large vehicle matrices are then answered from it
    /// (see `package::turn_matrix`) from the first on, where otherwise one
    /// has to be worth preparing them for itself
    /// ([`Self::set_matrix_preparation_limit`]), and walking and cycling routes bounded
    /// with turn-aware potentials where a query allows them (see
    /// `package::turn_cch`). Matrices keep their targets for later ones
    /// towards the same places. Each metric is customized on first use;
    /// `profiles` customizes theirs ahead, two per profile: routes' and
    /// strict matrix passes' (destination-only edges unusable). On
    /// Małopolskie (2.57 M edges, 4 threads) the car's two take 2.7 s, peak
    /// at 0.8 GB and keep 0.4; the topology is dropped after customizing.
    /// `None` without a node order or past the 31-bit arc ids.
    ///
    /// A package compiled with stored turn metrics
    /// (`CompileRequest::stored_turn_metrics`) has its searches and matrices
    /// use those without this call, which then builds the ones it lacks.
    pub fn prepare_turn_potentials(
        &self,
        profiles: &[crate::types::MobilityProfile],
    ) -> Option<turn_cch::TurnPotentialStats> {
        let sections = self.file.view();
        let turns = self.turn_cch.prepare(&sections)?.clone();
        turns.build_missing();
        let view = self.view();
        // Routes' metric, and strict matrix passes' (destination-only edges
        // masked), of each profile with a stored column.
        let missing = profiles
            .iter()
            .flat_map(|profile| [false, true].map(|masked| (*profile, masked)))
            .filter_map(|(profile, masked)| {
                turn_cch::TurnMetricKey::of(
                    &sections,
                    wayfarer_costing::turns::StoredTurnMetric { profile, masked },
                )
            })
            .filter(|key| !turns.has(*key))
            .collect::<Vec<_>>();
        let hold = (!missing.is_empty()).then(|| turns.hold_topology(&sections));
        for key in missing {
            turns.metric(&view, key);
        }
        drop(hold);
        turns.release_after_hold();
        Some(turns.stats())
    }

    /// The sections, with the complex-restriction automata the searches build.
    pub(crate) fn view(&self) -> SearchGraph<'_> {
        let sections = self.file.view();
        let cch = if crate::debug::potentials_off() {
            None
        } else {
            self.cch.prepare(&sections)
        };
        let turn_cch = match crate::debug::turn_potentials() {
            _ if cch.is_none() => None,
            Some(false) => None,
            Some(true) => self.turn_cch.prepare(&sections),
            None => self.turn_cch.for_search(&sections),
        };
        SearchGraph {
            sections,
            complex_automata: &self.complex_automata,
            profile_attrs: (&self.profile_attrs, &self.file),
            transitions: None,
            cch: cch.map(std::sync::Arc::as_ref),
            turn_cch: turn_cch.map(std::sync::Arc::as_ref),
        }
    }

    pub(crate) fn take_state(&self) -> SearchState {
        self.state_pool
            .lock()
            .ok()
            .and_then(|mut pool| pool.pop())
            .unwrap_or_else(|| {
                let counts = self.counts();
                SearchState::new(
                    counts.edge_count,
                    counts.node_count,
                    self.memory.paged_potential_slots(counts.node_count),
                )
            })
    }

    pub(crate) fn return_state(&self, mut state: SearchState) {
        state.reset();
        if self.memory == RoutePackageMemoryProfile::Mobile {
            state.trim();
        }
        state.release_pages_over(self.memory.kept_search_page_bytes());
        let kept = self
            .memory
            .pooled_search_states()
            .max(crate::query_pool::pooled_search_states());
        if let Ok(mut pool) = self.state_pool.lock()
            && pool.len() < kept
        {
            pool.push(state);
        }
        self.enforce_memory_budget();
    }

    /// Runs `work` on the matrix thread pool of the memory profile.
    ///
    /// On desktop that is one pool for the process, apart from rayon's global
    /// pool: routes hand small jobs to the global pool (alternatives, the
    /// recosts of a long route), and one that shared it with a matrix would
    /// wait until the matrix has no cells left to start. A caller already on
    /// a rayon thread keeps its pool, so a host bounds a matrix's threads by
    /// calling from a pool of its own.
    pub(crate) fn in_matrix_pool<T: Send>(&self, work: impl FnOnce() -> T + Send) -> T {
        let pool = self.matrix_pool.get_or_init(|| {
            self.memory.matrix_threads().and_then(|threads| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .thread_name(|index| format!("wayfarer-matrix-{index}"))
                    .build()
                    .ok()
            })
        });
        let shared = match pool {
            Some(_) => None,
            None => desktop_matrix_pool(),
        };
        match pool.as_ref().or(shared) {
            Some(pool) => pool.install(work),
            None => work(),
        }
    }
}

/// The matrix pool every desktop package shares, built on first use; `None`
/// on a rayon thread, or where threads can't be started.
fn desktop_matrix_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    if rayon::current_thread_index().is_some() {
        return None;
    }
    #[cfg(test)]
    if !test_mode::matrix_pool() {
        return None;
    }
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(rayon::current_num_threads())
            .thread_name(|index| format!("wayfarer-matrix-{index}"))
            .build()
            .ok()
    })
    .as_ref()
}

/// Unit tests force search modes on their own thread, so their matrices
/// start there unless a test asks for the pool.
#[cfg(test)]
pub(crate) mod test_mode {
    use std::cell::Cell;

    thread_local! {
        static MATRIX_POOL: Cell<bool> = const { Cell::new(false) };
    }

    /// Runs this thread's matrices on the matrix pool, as outside tests.
    pub(crate) fn set_matrix_pool(on: bool) {
        MATRIX_POOL.with(|cell| cell.set(on));
    }

    pub(super) fn matrix_pool() -> bool {
        MATRIX_POOL.with(Cell::get)
    }
}

/// The package's sections plus the complex-restriction automata, built per
/// profile on first use. Derefs to the sections.
#[derive(Clone, Copy)]
pub(crate) struct SearchGraph<'g> {
    sections: Sections<'g>,
    complex_automata: &'g [OnceLock<restrictions::ComplexAutomata>; AUTOMATA_SLOTS],
    /// The package's [`ProfileAttrTable`], built from its file on first use.
    profile_attrs: (&'g OnceLock<ProfileAttrTable>, &'g PackageFile),
    /// A request's transition costs (barriers, a SAR request's R2 entry and
    /// R4 barriers), which [`SearchGraph::turn_cost`] adds; `None` outside a
    /// request (map matching).
    pub(crate) transitions: Option<crate::transitions::Transitions>,
    /// The package's CCH potentials (`None`: no stored order, or turned
    /// off for a harness).
    pub(crate) cch: Option<&'g cch::CchPotentials>,
    /// The package's turn potentials, when built (see
    /// [`RoutingPackage::prepare_turn_potentials`]).
    pub(crate) turn_cch: Option<&'g turn_cch::TurnPotentials>,
}

impl<'g> Deref for SearchGraph<'g> {
    type Target = Sections<'g>;

    fn deref(&self) -> &Sections<'g> {
        &self.sections
    }
}

impl<'g> SearchGraph<'g> {
    /// This view with a request's transition costs.
    pub(crate) fn with_transitions(self, transitions: crate::transitions::Transitions) -> Self {
        Self {
            transitions: Some(transitions),
            ..self
        }
    }

    /// What the bicycle and truck profiles read about `edge` beyond its
    /// cost classes, in its direction of travel (defaults for a package
    /// without request sections).
    pub(crate) fn profile_attrs(&self, edge: usize) -> wayfarer_costing::ProfileEdgeAttrs {
        let (table, file) = self.profile_attrs;
        let table = table.get_or_init(|| ProfileAttrTable::build(file));
        let class = self
            .si_attr_class
            .get(self.edge_shared_info[edge] as usize)
            .map_or(usize::MAX, |class| *class as usize);
        let reversed =
            self.edge_flags[edge] & wayfarer_package::format::EDGE_FLAG_SHAPE_REVERSED != 0;
        table
            .per_class
            .get(class)
            .map(|pair| pair[usize::from(reversed)])
            .unwrap_or_default()
    }

    pub(crate) fn complex_automata(&self, profile_bit: u16) -> &'g restrictions::ComplexAutomata {
        // A profile without a slot (bit 0) has the last entry, which no
        // slot reaches.
        let slot = (profile_bit.trailing_zeros() as usize).min(AUTOMATA_SLOTS - 1);
        let automata: &'g [OnceLock<restrictions::ComplexAutomata>; AUTOMATA_SLOTS] =
            self.complex_automata;
        automata[slot].get_or_init(|| restrictions::ComplexAutomata::new(self, profile_bit))
    }
}

/// The bicycle and truck profiles' attributes
/// ([`wayfarer_costing::ProfileEdgeAttrs`]) per attribute class, for travel
/// along its shape and against it: what a derived bicycle or truck column
/// reads per edge, decoded once instead of once per edge.
pub(crate) struct ProfileAttrTable {
    per_class: Vec<[wayfarer_costing::ProfileEdgeAttrs; 2]>,
}

impl ProfileAttrTable {
    fn build(file: &PackageFile) -> Self {
        use wayfarer_costing::ProfileEdgeAttrs;
        use wayfarer_package::TraversalDirection;
        let Some(request) = file.request_view() else {
            return Self {
                per_class: Vec::new(),
            };
        };
        // Sequential: it is built inside a `OnceLock` that the derived
        // columns' parallel costing reads, and a rayon worker waiting in
        // this build could steal one of those tasks and wait on the lock it
        // holds.
        let per_class = (0..request.attr_class_count())
            .map(|class| {
                request.class_leg_info(class).map_or_else(
                    || [ProfileEdgeAttrs::default(); 2],
                    |info| {
                        [
                            ProfileEdgeAttrs::from_shared_info(&info, TraversalDirection::Forward),
                            ProfileEdgeAttrs::from_shared_info(&info, TraversalDirection::Backward),
                        ]
                    },
                )
            })
            .collect();
        Self { per_class }
    }
}

#[cfg(test)]
impl RoutingPackage {
    /// Legacy correlator reach metric: distinct edges whose mode mask admits
    /// `profile`, reachable forward from the end of the edge (or backward from
    /// its start), capped at `max_edge_count`. The count is min(reachable,
    /// cap), so traversal order does not matter. The correlator counts with
    /// `request::ReachCounter`; this is its reference in tests.
    #[cfg(test)]
    pub(crate) fn reach_edge_count(
        &self,
        edge: u32,
        profile: MobilityProfile,
        max_edge_count: usize,
        outgoing: bool,
    ) -> Option<usize> {
        if max_edge_count == 0 {
            return Some(0);
        }
        let g = self.view();
        let bit = g.profile_bit(profile);
        let start = if outgoing {
            g.edge_target[edge as usize]
        } else {
            g.edge_source(edge as usize)
        };
        // At most `max_edge_count` edges are recorded and each recorded edge
        // contributes at most one new node, so small linear buffers suffice.
        let mut seen_edges = Vec::with_capacity(max_edge_count.min(256));
        let mut nodes = Vec::with_capacity(max_edge_count.min(256) + 1);
        nodes.push(start);
        let mut cursor = 0;
        while cursor < nodes.len() {
            let node = nodes[cursor] as usize;
            cursor += 1;
            let candidates: Vec<u32> = if outgoing {
                (g.first_out[node]..g.first_out[node + 1]).collect()
            } else {
                g.in_edges(node).map(|(edge, _)| edge).collect()
            };
            for candidate in candidates {
                if g.edge_access.profiles(candidate as usize) & bit == 0
                    || seen_edges.contains(&candidate)
                {
                    continue;
                }
                seen_edges.push(candidate);
                if seen_edges.len() >= max_edge_count {
                    return Some(seen_edges.len());
                }
                let next = if outgoing {
                    g.edge_target[candidate as usize]
                } else {
                    g.edge_source(candidate as usize)
                };
                if !nodes.contains(&next) {
                    nodes.push(next);
                }
            }
        }
        Some(seen_edges.len())
    }
}
