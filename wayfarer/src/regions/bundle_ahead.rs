//! What a bundle route will read, prepared before its search asks for it
//! (`docs/design/format-3.md`, section 6).
//!
//! A search that finds its containers one after another waits for the disk
//! at every step: each container's checks, its portals' ancestors, then the
//! nodes along the route, a page fault at a time. But once the overlay's
//! forward side is done, the containers the route will cross are known: its
//! best path runs through them. [`Corridor::prepare`] makes their potentials
//! side by side, asking for what each reads in one go, and then walks the
//! way the potential points through each container, which reads what the
//! search will read there.
//!
//! None of this changes a route. A prepared potential is the one the search
//! would have made ([`super::bundle::Guided`] finds it by its key), the walk
//! only reads, and a container the overlay's path misses is prepared when
//! the search reaches it, as before.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use rayon::prelude::*;
use rustc_hash::FxHashSet;
use wayfarer_package::format::RoutingPackageError;
use wayfarer_package::read_ahead::ReadAhead;

use super::bundle::{Bundle, Guide, NO_STATE, OverlayLabels, get_or_compute, potential_seeds};
use super::bundle_search::Side;
use crate::clock::Stopwatch;
use crate::package::cch::{CchPotential, PotentialScratch};
use crate::package::restrictions::ROOT;
use crate::query_pool::build_shared;
use crate::types::{MobilityProfile, RouteCostingOptions};

/// Edges [`Corridor::walk`] follows at most through a container. Routes
/// across Europe's containers take 100 to 400 each, along the length of
/// Norway 2,000.
const WALK_EDGES: usize = 4096;

/// A walk that takes less than this per edge, and [`WALK_START_US`], found
/// everything in memory, and later routes don't walk the container. Over
/// Europe 99 of 100 walks did in memory, at 4 microseconds an edge on most;
/// from a disk most took 100 or more.
const WALK_EDGE_US: f64 = 15.0;
const WALK_START_US: f64 = 200.0;

/// A container's bounds are read ahead when some landmarks' bound over it is
/// at most this many times the least one. On 18 routes across Europe the
/// overlay settled states up to 1.13 times it, 1.06 on most.
const BOUNDS_RATIO: f64 = 1.05;

/// With everything in memory, fewer containers than this are left to the
/// search: handing them to threads takes longer than making the potentials.
const IN_MEMORY_TASKS: usize = 8;

/// A container the overlay's best path enters, and the entering row there.
type Entered = (usize, usize);

impl Bundle {
    /// Reads what every route of `profile` asks of every container (its
    /// restriction automata, its column's parameters) side by side, on the
    /// profile's first route.
    pub(super) fn prepare_profile(&self, profile: MobilityProfile) {
        let Some(region) = self.regions.first() else {
            return;
        };
        let slot = region.package.profile_bit(profile).trailing_zeros() as usize;
        let Some(prepared) = self.prepared_profiles.get(slot) else {
            return;
        };
        get_or_compute(prepared, || {
            self.regions.par_iter().for_each(|region| {
                let handle = region.package.request_column_sar(
                    profile,
                    &RouteCostingOptions::default(),
                    true,
                    None,
                );
                let view = region.package.view();
                std::hint::black_box(Side::new(&view, &handle, profile).profile_bit);
            });
        });
    }

    /// Reads and transposes side by side the bounds of the containers the
    /// overlay is likely to reach, by the landmarks' bounds `from_sources`
    /// of each state and those to the targets, which `fill` puts into its
    /// argument, while few containers' are. Later routes find most of them there, and read the others as
    /// they reach them.
    pub(super) fn read_bounds_ahead(
        &self,
        column: usize,
        bounds: &[&[f32]],
        from_sources: &[f64],
        fill: impl FnOnce(&mut [f64]),
    ) {
        let missing = |at: usize| self.regions[at].transposed[column].get().is_none();
        let count = self.regions.len();
        if 2 * (0..count).filter(|at| missing(*at)).count() < count {
            return;
        }
        let mut to_targets = vec![0.0; from_sources.len()];
        fill(&mut to_targets);
        let mut least = vec![f64::INFINITY; count];
        for ((at, from), to) in self.state_region.iter().zip(from_sources).zip(&to_targets) {
            let least = &mut least[*at as usize];
            *least = least.min(from + to);
        }
        let limit = least.iter().copied().fold(f64::INFINITY, f64::min) * BOUNDS_RATIO;
        let near = (0..count)
            .filter(|at| least[*at] <= limit && missing(*at))
            .collect::<Vec<_>>();
        for at in &near {
            self.regions[*at].package.file().ahead().range(bounds[*at]);
        }
        near.par_iter().with_max_len(1).for_each(|at| {
            self.transposed(*at, column);
        });
    }

    /// The overlay's best path from entering state `first` to the targets,
    /// by the overlay's `labels` (exact along it): the containers it enters,
    /// in order.
    pub(super) fn overlay_path(
        &self,
        first: u32,
        labels: &[f64],
        bounds: &[&[f32]],
    ) -> Vec<Entered> {
        let mut path = Vec::new();
        let mut state = first;
        // A path enters no state twice; the limit is for bounds of zero.
        while path.len() < self.regions.len() * 4 {
            let at = self.state_region[state as usize] as usize;
            let row = (state - self.first_state[at]) as usize;
            path.push((at, row));
            let here = &self.regions[at];
            let width = here.leaving.len();
            let onwards = bounds[at][row * width..(row + 1) * width]
                .iter()
                .zip(&here.crosses_into_state)
                .filter(|(_, into)| **into != NO_STATE)
                .map(|(bound, into)| (f64::from(*bound) + labels[*into as usize], *into))
                .min_by(|a, b| a.0.total_cmp(&b.0));
            match onwards {
                // Else the label is the bound to a target in the container.
                Some((label, into)) if label <= labels[state as usize] => state = into,
                _ => break,
            }
        }
        path
    }
}

/// A route after its overlay, before its search.
pub(super) struct Corridor<'q, 'a, 'g> {
    pub(super) bundle: &'q Bundle,
    pub(super) sides: &'q [Side<'g>],
    pub(super) guides: &'q [Guide<'a>],
    pub(super) overlay: &'q OverlayLabels,
    /// Takes what a container's checks found wrong ([`potential_seeds`]).
    pub(super) failed: &'q OnceLock<RoutingPackageError>,
    /// The stored cost column of the potentials.
    pub(super) column: usize,
    /// By container: the targets it holds, and the sources
    /// ([`Bundle::guidance`]).
    pub(super) targets: &'q [Vec<(u32, f64)>],
    pub(super) sources: &'q [Vec<(u32, f64)>],
}

/// One potential to prepare.
struct Task {
    region: usize,
    scratch: PotentialScratch,
}

impl Corridor<'_, '_, '_> {
    /// Leaves in `scratch` (by container) the potentials to the targets in
    /// the containers `path` enters and those that hold an end.
    pub(super) fn prepare(&self, path: &[Entered], scratch: &[&RefCell<PotentialScratch>]) {
        let holds_end =
            |region: &usize| !self.targets[*region].is_empty() || !self.sources[*region].is_empty();
        // Threads that wait for the disk are worth starting where a query
        // has few of its own.
        let waits = path.iter().any(|(region, _)| !self.in_memory(*region));
        let mut listed = FxHashSet::default();
        let tasks = (0..self.sides.len())
            .filter(holds_end)
            .chain(path.iter().map(|(region, _)| *region))
            .filter(|region| listed.insert(*region))
            .map(|region| Task {
                region,
                scratch: scratch[region].take(),
            })
            .collect::<Vec<_>>();
        if !waits && tasks.len() < IN_MEMORY_TASKS {
            for task in tasks {
                scratch[task.region].replace(task.scratch);
            }
            return;
        }
        let run = |task| self.run(task, path);
        let side_by_side = |tasks: Vec<Task>| -> Vec<Task> {
            tasks.into_par_iter().with_max_len(1).map(run).collect()
        };
        let done = if tasks.len() <= 1 {
            tasks.into_iter().map(run).collect()
        } else if waits {
            build_shared(|| side_by_side(tasks))
        } else {
            side_by_side(tasks)
        };
        for task in done {
            scratch[task.region].replace(task.scratch);
        }
    }

    /// Whether an earlier route found container `region` in memory.
    fn in_memory(&self, region: usize) -> bool {
        let columns = &self.bundle.regions[region].in_memory;
        columns.load(Ordering::Relaxed) >> self.column & 1 != 0
    }

    fn run(&self, task: Task, path: &[Entered]) -> Task {
        let Task {
            region: at,
            scratch,
        } = task;
        let region = &self.bundle.regions[at];
        let guide = &self.guides[at];
        let mut ahead = (!self.in_memory(at)).then(|| region.package.file().ahead());
        // A failed check gives no seeds and fails the route.
        let checked = region.package.check_deferred().is_ok();
        if let Some(ahead) = ahead.as_ref().filter(|_| checked) {
            let ancestors = region.portals().ancestors_of(self.column);
            CchPotential::read_ahead_new(guide.metric, false, ancestors, ahead);
        }
        let ends = &self.targets[at];
        let seeds = potential_seeds(self.bundle, self.overlay, self.failed, ends, at, false);
        let scratch = RefCell::new(scratch);
        if !seeds.is_empty() {
            let potential = CchPotential::new(guide.metric, &seeds, false, guide.factor, &scratch);
            if let Some(ahead) = ahead.as_mut() {
                let started = Stopwatch::start();
                if let Some(edges) = self.walk_from_ends(at, path, &potential, ahead)
                    && started.elapsed_ms() * 1e3 < WALK_START_US + edges as f64 * WALK_EDGE_US
                {
                    region
                        .in_memory
                        .fetch_or(1 << self.column, Ordering::Relaxed);
                }
            }
        }
        Task {
            region: at,
            scratch: scratch.into_inner(),
        }
    }

    /// Walks container `at` from where `path` enters it, and from the
    /// source in it whose way on is the cheapest. Returns the edges walked;
    /// `None` when no way starts there.
    fn walk_from_ends(
        &self,
        at: usize,
        path: &[Entered],
        potential: &CchPotential<'_>,
        ahead: &mut ReadAhead<'_>,
    ) -> Option<usize> {
        let g = &self.sides[at].g;
        let entering = &self.bundle.regions[at].entering;
        let source = self.sources[at]
            .iter()
            .map(|(node, offset)| (offset + potential.get_ahead(*node, ahead), *node))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, node)| node);
        path.iter()
            .filter(|(region, _)| *region == at)
            .map(|(_, row)| g.edge_target(entering[*row] as usize))
            .chain(source)
            .map(|start| self.walk(at, start, potential, ahead))
            .reduce(|walked, more| walked + more)
    }

    /// Follows the edges `potential` prices best through container `at`,
    /// from `start` until it falls no further (at a target or where the way
    /// leaves), reading what the search reads to settle each and to return
    /// it. Turn costs and restrictions are read but not followed. Returns
    /// the edges walked.
    fn walk(
        &self,
        at: usize,
        start: u32,
        potential: &CchPotential<'_>,
        ahead: &mut ReadAhead<'_>,
    ) -> usize {
        let side = &self.sides[at];
        let g = &side.g;
        let kinds = g.piece_kinds.column(self.column);
        let ask = |ahead: &mut ReadAhead<'_>, node: u32| {
            ahead.node(g, node, side.column.cost, side.column.duration);
            if let Some(kinds) = kinds {
                ahead.kinds(kinds, node);
            }
        };
        let mut node = start;
        let mut left = f64::INFINITY;
        let mut last = None;
        for walked in 0..WALK_EDGES {
            if g.is_stub(node) {
                return walked;
            }
            ask(ahead, node);
            let mut best: Option<(f64, u32)> = None;
            for edge in g.first_out[node as usize]..g.first_out[node as usize + 1] {
                let cost = side.cost(edge);
                if !cost.is_finite() || side.restricted(ROOT, last, edge) {
                    continue;
                }
                if let Some(last) = last {
                    std::hint::black_box(g.turn_cost(last, edge));
                }
                let target = g.edge_target(edge as usize);
                if g.is_stub(target) {
                    continue;
                }
                let through = cost + potential.get_ahead(target, ahead);
                if best.is_none_or(|(least, _)| through < least) {
                    best = Some((through, edge));
                }
            }
            let Some((through, edge)) = best.filter(|(through, _)| through.is_finite()) else {
                return walked;
            };
            let target = g.edge_target(edge as usize);
            ask(ahead, target);
            std::hint::black_box((
                g.portal_ref_of_edge(edge as usize),
                g.edge_length[edge as usize],
                side.column.duration(edge),
                kinds.map(|kinds| kinds.kind(target)),
            ));
            let onwards = through - side.cost(edge);
            if onwards >= left {
                return walked;
            }
            (node, left, last) = (target, onwards, Some(edge));
        }
        WALK_EDGES
    }
}
