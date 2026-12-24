//! Turn metrics as they are kept and stored: a customized turn CCH
//! ([`crate::turn_cch`]) without the arcs it cannot use, each direction
//! apart ([`DirectedArcs`]), with the elimination tree. On a turn graph most
//! arcs are unusable at least one way (turns are directed, and a column
//! leaves many edges unusable), so this is a fraction of the topology and
//! the metric it was made from, and all a query needs.
//!
//! A package can store them ([`Section::TurnRank`] and the four sections
//! after it, `docs/design/stored-turn-metrics.md`): an engine then reads
//! them where the package is mapped, instead of building the topology and
//! customizing it. [`StoredTurns`] is the sections' view, [`TurnMetrics`]
//! what a compile puts in them.
//!
//! [`Section::TurnRank`]: crate::format::Section::TurnRank

use std::ops::Range;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;

use rayon::prelude::*;

use crate::cch::{CchArcs, CchArray, NO_NODE, round_down};
use crate::cch_push::{infinite, lower};
use crate::format::{all_of, ascending, distinct_below};

/// Ranks per parallel task.
const CHUNK: usize = 1 << 13;

/// The usable arcs of a metric in one direction: per rank `x`, the higher
/// ranks `y` with a finite weight that way, `first[x]..first[x + 1]`, heads
/// ascending.
pub struct DirectedArcs {
    pub first: CchArray<u32>,
    pub head: CchArray<u32>,
    pub weight: CchArray<f32>,
}

impl DirectedArcs {
    #[inline]
    pub fn arcs(&self, x: usize) -> Range<usize> {
        self.first[x] as usize..self.first[x + 1] as usize
    }

    /// Bytes of heap (none when stored).
    pub fn heap_bytes(&self) -> usize {
        self.first.heap_bytes() + self.head.heap_bytes() + self.weight.heap_bytes()
    }

    /// The usable arcs up and down of a metric on `topology`. One direction
    /// at a time, so that the first's weights are freed before the second's
    /// arcs take memory.
    pub fn both(topology: &CchArcs, up: Vec<f32>, down: Vec<f32>) -> (Self, Self) {
        let up_arcs = Self::of(topology, &up);
        drop(up);
        (up_arcs, Self::of(topology, &down))
    }

    /// The arcs of `topology` whose `weights` are finite.
    fn of(topology: &CchArcs, weights: &[f32]) -> Self {
        let n = topology.node_count();
        let counts = (0..n)
            .into_par_iter()
            .with_min_len(1 << 12)
            .map(|x| {
                weights[topology.up(x)]
                    .iter()
                    .filter(|w| w.is_finite())
                    .count() as u32
            })
            .collect::<Vec<_>>();
        let mut first = Vec::with_capacity(n + 1);
        first.push(0u32);
        let mut total = 0u32;
        for count in counts {
            total += count;
            first.push(total);
        }
        let (mut head, mut weight) = (vec![0u32; total as usize], vec![0f32; total as usize]);
        // Chunks of ranks, each with its part of the arrays.
        let mut chunks = Vec::with_capacity(n.div_ceil(CHUNK));
        let (mut heads, mut finite) = (head.as_mut_slice(), weight.as_mut_slice());
        for start in (0..n).step_by(CHUNK) {
            let ranks = start..(start + CHUNK).min(n);
            let len = (first[ranks.end] - first[ranks.start]) as usize;
            let (head_part, head_rest) = heads.split_at_mut(len);
            let (weight_part, weight_rest) = finite.split_at_mut(len);
            (heads, finite) = (head_rest, weight_rest);
            chunks.push((ranks, head_part, weight_part));
        }
        chunks.into_par_iter().for_each(|(ranks, heads, finite)| {
            let arcs =
                topology.first_up[ranks.start] as usize..topology.first_up[ranks.end] as usize;
            let kept = topology.up_head[arcs.clone()]
                .iter()
                .zip(&weights[arcs])
                .filter(|(_, w)| w.is_finite());
            for ((y, w), (head, weight)) in kept.zip(heads.iter_mut().zip(finite)) {
                (*head, *weight) = (*y, *w);
            }
        });
        Self {
            first: CchArray::Built(first),
            head: CchArray::Built(head),
            weight: CchArray::Built(weight),
        }
    }
}

/// The bit of a stored metric in its sections' `param`: of profile slot
/// `slot`'s routes, or with `masked` of its strict matrix passes (whose
/// destination-only edges are unusable). `None` past the slots a `param`
/// has bits for.
pub fn metric_bit(slot: usize, masked: bool) -> Option<u32> {
    let bit = 2 * slot + usize::from(masked);
    (bit < 32).then(|| 1 << bit)
}

/// What a compile stores: the order and tree, and per metric its usable
/// arcs up and down.
pub struct TurnMetrics {
    /// The turn costs' revision the metrics count.
    pub revision: u32,
    /// Turn-graph vertex ([`crate::turn_cch::TurnStates`]: the package's
    /// edges first) → rank.
    pub rank: Vec<u32>,
    /// By rank, the elimination-tree parent.
    pub parent: Vec<u32>,
    /// By ascending bit ([`metric_bit`]): the bit, the arcs up, the arcs
    /// down.
    pub metrics: Vec<(u32, DirectedArcs, DirectedArcs)>,
}

impl TurnMetrics {
    /// The metrics' bits.
    pub fn mask(&self) -> u32 {
        self.metrics.iter().fold(0, |mask, (bit, ..)| mask | bit)
    }

    /// The arrays of one kind in the order they are stored: metric by
    /// metric, up then down.
    pub(crate) fn directions(&self) -> impl Iterator<Item = &DirectedArcs> {
        self.metrics.iter().flat_map(|(_, up, down)| [up, down])
    }
}

/// [`DirectedArcs`] where they are stored.
#[derive(Clone, Copy)]
pub struct TurnArcs<'g> {
    pub first: &'g [u32],
    pub head: &'g [u32],
    pub weight: &'g [f32],
}

impl TurnArcs<'_> {
    #[inline]
    fn arcs(&self, x: usize) -> Range<usize> {
        self.first[x] as usize..self.first[x + 1] as usize
    }

    /// These arcs as a metric's, read in place.
    ///
    /// # Safety
    /// As [`CchArray::stored`].
    pub unsafe fn stored(self) -> DirectedArcs {
        // SAFETY: the caller's promise.
        unsafe {
            DirectedArcs {
                first: CchArray::stored(self.first),
                head: CchArray::stored(self.head),
                weight: CchArray::stored(self.weight),
            }
        }
    }
}

/// A package's stored turn metrics, checked at open; empty without them.
#[derive(Clone, Copy, Default)]
pub struct StoredTurns<'g> {
    /// The turn costs' revision the metrics count
    /// (`wayfarer_costing::turns::TURN_COST_REVISION` when they were made).
    pub revision: u32,
    /// The metrics' bits ([`metric_bit`]).
    pub metrics: u32,
    pub rank: &'g [u32],
    pub parent: &'g [u32],
    pub first: &'g [u32],
    pub head: &'g [u32],
    pub weight: &'g [f32],
}

impl<'g> StoredTurns<'g> {
    pub fn is_empty(&self) -> bool {
        self.metrics == 0
    }

    /// The usable arcs up and down of the metric `bit` names; `None` when
    /// it isn't stored.
    pub fn metric(&self, bit: u32) -> Option<(TurnArcs<'g>, TurnArcs<'g>)> {
        if self.metrics & bit == 0 {
            return None;
        }
        let before = (self.metrics & (bit - 1)).count_ones() as usize;
        let mut directions = self.directions().skip(2 * before);
        Some((directions.next()??, directions.next()??))
    }

    /// Every metric's arcs up then down, in the order stored; `None` for
    /// one that leaves its arrays.
    fn directions(&self) -> impl Iterator<Item = Option<TurnArcs<'g>>> {
        let Self {
            first,
            head,
            weight,
            ..
        } = *self;
        let mut at = 0usize;
        first.chunks_exact(self.rank.len() + 1).map(move |first| {
            let end = at.checked_add(*first.last()? as usize)?;
            let arcs = TurnArcs {
                first,
                head: head.get(at..end)?,
                weight: weight.get(at..end)?,
            };
            at = end;
            Some(arcs)
        })
    }

    /// Whether the arrays are what a query relies on, for `edge_count`
    /// edges: there are at least as many vertices, the ranks are a permutation, parents and heads lie above their
    /// rank, every head is one of its rank's ancestors, heads ascend, and
    /// the weights are finite and not negative.
    pub(crate) fn is_well_formed(&self, edge_count: usize) -> bool {
        let directions = 2 * self.metrics.count_ones() as usize;
        let vertex_count = self.rank.len();
        if (vertex_count < edge_count && !self.is_empty())
            || self.parent.len() != vertex_count
            || vertex_count >= NO_NODE as usize
            || self.head.len() != self.weight.len()
            || (vertex_count + 1).checked_mul(directions) != Some(self.first.len())
            || !distinct_below(self.rank, vertex_count)
        {
            return false;
        }
        let Some(tree) = Ancestry::of(self.parent) else {
            return false;
        };
        let mut total = 0;
        for arcs in self.directions() {
            let Some(arcs) = arcs else {
                return false;
            };
            total += arcs.head.len();
            if arcs.first[0] != 0 || !ascending(arcs.first) {
                return false;
            }
            let ok = (0..vertex_count.div_ceil(CHUNK))
                .into_par_iter()
                .all(|chunk| {
                    let start = chunk * CHUNK;
                    (start..(start + CHUNK).min(vertex_count)).all(|x| {
                        let mut below = x as u32;
                        arcs.head[arcs.arcs(x)].iter().all(|head| {
                            let above = *head > below;
                            below = *head;
                            above && (*head as usize) < vertex_count && tree.is_above(*head, x)
                        })
                    })
                });
            if !ok {
                return false;
            }
        }
        total == self.head.len() && all_of(self.weight, |w| *w >= 0.0 && w.is_finite())
    }
}

/// The elimination tree's subtrees as nested intervals.
struct Ancestry {
    start: Vec<u32>,
    end: Vec<u32>,
}

impl Ancestry {
    /// `None` when a parent is not above its child.
    fn of(parent: &[u32]) -> Option<Self> {
        let n = parent.len();
        // Subtree sizes first, then each node's interval in its parent's,
        // from the parent's end down: what is left below its children is
        // where its own starts.
        let mut start = vec![1u32; n];
        for (x, p) in parent.iter().enumerate() {
            if *p == NO_NODE {
                continue;
            }
            if *p as usize <= x || *p as usize >= n {
                return None;
            }
            start[*p as usize] += start[x];
        }
        let mut end = vec![0u32; n];
        let mut roots = n as u32;
        for x in (0..n).rev() {
            let size = start[x];
            let free = match parent[x] {
                NO_NODE => &mut roots,
                p => &mut start[p as usize],
            };
            end[x] = *free;
            *free -= size;
            start[x] = end[x] - 1;
        }
        // A node's own place is the last of its interval; a leaf's interval
        // is that place alone.
        Some(Self { start, end })
    }

    /// Whether `y` is a proper ancestor of `x`.
    #[inline]
    fn is_above(&self, y: u32, x: usize) -> bool {
        let y = y as usize;
        self.start[y] <= self.start[x] && self.end[x] < self.end[y]
    }
}

/// How many of the ascending `heads` are below `head`, looking near the
/// first ones first.
#[inline]
fn first_at_least(heads: &[u32], head: u32) -> usize {
    let mut step = 1;
    while step < heads.len() && heads[step] < head {
        step *= 2;
    }
    let from = step / 2;
    from + heads[from..heads.len().min(step + 1)].partition_point(|h| *h < head)
}

/// Whether `up` and `down` are the metric customizing gives on the turn
/// graph `inputs` describes (as [`crate::cch_push::customize_pushing`]'s)
/// in the order `rank`, bit for bit, less its infinite weights.
///
/// Customization makes each arc the least of its input and its lower
/// triangles' sums, a triangle's sides being lower arcs. So the arcs are
/// right when each is that least value computed from the stored arcs
/// themselves, and none is missing: no topology is built, and one
/// direction's weights are all the memory it takes.
pub fn is_customized<I>(rank: &[u32], up: TurnArcs<'_>, down: TurnArcs<'_>, inputs: I) -> bool
where
    I: Fn(u32, &mut dyn FnMut(u32, f32)) + Sync,
{
    [true, false].into_iter().all(|upward| {
        let (arcs, lower_side, higher_side) = if upward {
            // y → x → z.
            (up, down, up)
        } else {
            // z → x → y.
            (down, up, down)
        };
        let least = infinite(arcs.head.len());
        let complete = AtomicBool::new(true);
        let missing = || complete.store(false, Relaxed);
        (0..rank.len() as u32)
            .into_par_iter()
            .with_min_len(1 << 10)
            .for_each(|e| {
                let from = rank[e as usize];
                inputs(e, &mut |f, weight| {
                    let to = rank[f as usize];
                    if to == from || (from < to) != upward || !weight.is_finite() {
                        return;
                    }
                    let of_low = arcs.arcs(from.min(to) as usize);
                    match arcs.head[of_low.clone()].binary_search(&from.max(to)) {
                        Ok(at) => lower(&least[of_low.start + at], weight),
                        Err(_) => missing(),
                    }
                });
            });
        (0..rank.len())
            .into_par_iter()
            .with_min_len(1 << 8)
            .for_each(|x| {
                let (ys, zs) = (lower_side.arcs(x), higher_side.arcs(x));
                let (zs, z_weights) = (&higher_side.head[zs.clone()], &higher_side.weight[zs]);
                for (y, y_weight) in lower_side.head[ys.clone()]
                    .iter()
                    .zip(&lower_side.weight[ys])
                {
                    let of_y = arcs.arcs(*y as usize);
                    let heads = &arcs.head[of_y.clone()];
                    let mut j = 0;
                    for i in zs.partition_point(|z| z <= y)..zs.len() {
                        j += first_at_least(&heads[j..], zs[i]);
                        if heads.get(j) != Some(&zs[i]) {
                            missing();
                            return;
                        }
                        let through = f64::from(*y_weight) + f64::from(z_weights[i]);
                        lower(&least[of_y.start + j], round_down(through));
                    }
                }
            });
        complete.load(Relaxed)
            && least
                .par_iter()
                .zip(arcs.weight)
                .with_min_len(1 << 14)
                .all(|(least, weight)| least.load(Relaxed) == weight.to_bits())
    })
}
