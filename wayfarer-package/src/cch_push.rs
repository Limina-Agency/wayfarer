//! Customization by pushing: [`crate::cch::customize`]'s metric without its
//! [`CustomizationArrays`], for the
//! topologies where those arrays cost the most, turn graphs.
//!
//! `customize` relaxes a node's arcs from its lower neighbours' ("pull"),
//! which needs the downward arcs listed too: two more words per arc, twice
//! what the arcs themselves take. Here a node, once its own arcs are final,
//! lowers the arcs between its upper neighbours by the triangles it is the
//! lowest node of ("push"), which needs only the upward arcs. Several nodes
//! of one elimination-tree level can lower the same arc, so weights are
//! lowered atomically. A node also skips every triangle with an unusable
//! side before looking its arc up; on a turn graph, where turns are
//! directed, that is most of them.
//!
//! A weight is the least of its input and its triangles' sums, each rounded
//! down, whatever the order they come in, so the metric is the same bits as
//! `customize`'s, on any number of threads.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU32};

use rayon::prelude::*;

use crate::cch::{CchArcs, CustomizationArrays, round_down, small_batches};

/// A topology's nodes by elimination-tree level, leaves first.
pub struct TreeLevels {
    /// Ranks by level, and where each level starts.
    order: Vec<u32>,
    start: Vec<u32>,
}

impl TreeLevels {
    pub fn of(arcs: &CchArcs) -> Self {
        let (order, start) = CustomizationArrays::levels(arcs);
        Self { order, start }
    }

    /// As many as the longest path down the tree has nodes.
    pub fn count(&self) -> usize {
        self.start.len() - 1
    }

    /// Bytes of heap.
    pub fn heap_bytes(&self) -> usize {
        (self.order.len() + self.start.len()) * 4
    }
}

/// An upper neighbour of the node being relaxed, by an arc usable one way.
#[derive(Clone, Copy)]
struct Side {
    /// Its rank.
    node: u32,
    /// Its place among the node's upper neighbours.
    place: u32,
    weight: f32,
}

/// The usable arcs of the node being relaxed, by rank of the neighbour: from
/// a neighbour to the node, and from the node to one.
#[derive(Default)]
struct Sides {
    enter: Vec<Side>,
    leave: Vec<Side>,
}

/// Customizes a graph on `arcs`, its topology: per arc, the weight lower →
/// higher rank and higher → lower. `inputs(v, add)` calls `add(w, weight)`
/// for every edge of the graph from node `v` to `w`; weights are at least 0,
/// infinite for an unusable edge. `None` when `arcs` lacks the arc of a
/// usable edge.
pub fn customize_pushing<I>(
    arcs: &CchArcs,
    levels: &TreeLevels,
    inputs: I,
) -> Option<(Vec<f32>, Vec<f32>)>
where
    I: Fn(u32, &mut dyn FnMut(u32, f32)) + Sync,
{
    let pusher = Pusher {
        arcs,
        up: infinite(arcs.arc_count()),
        down: infinite(arcs.arc_count()),
    };
    if !pusher.add_inputs(inputs) {
        return None;
    }
    let mut sides = Sides::default();
    for level in levels.start.windows(2) {
        let nodes = &levels.order[level[0] as usize..level[1] as usize];
        if let [node] = nodes {
            pusher.relax(*node as usize, &mut sides);
        } else {
            nodes
                .par_iter()
                .with_min_len(if small_batches() { 1 } else { 16 })
                .for_each_init(Sides::default, |sides, node| {
                    pusher.relax(*node as usize, sides);
                });
        }
    }
    Some((weights(pusher.up), weights(pusher.down)))
}

struct Pusher<'a> {
    arcs: &'a CchArcs,
    /// Per arc, the bits of its weights: of numbers at least 0, the least
    /// has the least bits.
    up: Vec<AtomicU32>,
    down: Vec<AtomicU32>,
}

impl Pusher<'_> {
    /// Starts every arc at the least of the edges it stands for; whether
    /// each usable edge has one.
    fn add_inputs<I>(&self, inputs: I) -> bool
    where
        I: Fn(u32, &mut dyn FnMut(u32, f32)) + Sync,
    {
        let complete = AtomicBool::new(true);
        let order = &self.arcs.order;
        (0..self.arcs.node_count() as u32)
            .into_par_iter()
            .with_min_len(1 << 10)
            .for_each(|v| {
                let from = order.rank(v);
                inputs(v, &mut |w, weight| {
                    let to = order.rank(w);
                    if to == from || !weight.is_finite() {
                        return;
                    }
                    debug_assert!(weight >= 0.0);
                    let (low, high) = (from.min(to), from.max(to));
                    let arcs = self.arcs.up(low as usize);
                    let Ok(at) = self.arcs.up_head[arcs.clone()].binary_search(&high) else {
                        complete.store(false, Relaxed);
                        return;
                    };
                    let weights = if from == low { &self.up } else { &self.down };
                    lower(&weights[arcs.start + at], weight);
                });
            });
        complete.into_inner()
    }

    /// Lowers the arcs between `x`'s upper neighbours by the triangles
    /// through `x`, whose own arcs are final.
    fn relax(&self, x: usize, sides: &mut Sides) {
        sides.enter.clear();
        sides.leave.clear();
        let arcs = self.arcs.up(x);
        let heads = &self.arcs.up_head[arcs.clone()];
        let (up, down) = (&self.up[arcs.clone()], &self.down[arcs]);
        for (place, ((node, up), down)) in heads.iter().zip(up).zip(down).enumerate() {
            let side = |weight| Side {
                node: *node,
                place: place as u32,
                weight,
            };
            let (enter, leave) = (load(down), load(up));
            if enter.is_finite() {
                sides.enter.push(side(enter));
            }
            if leave.is_finite() {
                sides.leave.push(side(leave));
            }
        }
        let Sides { enter, leave } = sides;
        // y → x → z lowers y's arc to z up; z → x → y lowers it down.
        self.relax_pairs(enter, leave, &self.up);
        self.relax_pairs(leave, enter, &self.down);
    }

    /// Lowers `weights` of the arcs from each of `lower` to each of `higher`
    /// above it by the two sides' sum.
    fn relax_pairs(&self, lower: &[Side], higher: &[Side], weights: &[AtomicU32]) {
        let split = if small_batches() { 4 } else { 1 << 13 };
        let pairs = |y: &Side| {
            let from = higher.partition_point(|z| z.node <= y.node);
            self.relax_side(y, &higher[from..], weights);
        };
        if lower.len() * higher.len() < split {
            lower.iter().for_each(pairs);
        } else {
            // Each of `lower` has arcs of its own.
            lower
                .par_iter()
                .with_min_len((split / 4).div_ceil(higher.len()))
                .for_each(pairs);
        }
    }

    /// Lowers `weights` of the arcs from `y` to each of `higher`.
    #[inline]
    fn relax_side(&self, y: &Side, higher: &[Side], weights: &[AtomicU32]) {
        let arcs = self.arcs.up(y.node as usize);
        let heads = &self.arcs.up_head[arcs.clone()];
        let weights = &weights[arcs];
        // The node's neighbours above `y` are all `y`'s too, so `y`'s arc to
        // one is at least as many places on as the node's.
        let (mut j, mut place) = (0, y.place + 1);
        for z in higher {
            j += (z.place - place) as usize;
            place = z.place;
            while heads[j] < z.node {
                j += 1;
            }
            debug_assert_eq!(heads[j], z.node);
            let through = f64::from(y.weight) + f64::from(z.weight);
            // A sum at or above a weight is not below it rounded down.
            if through < f64::from(load(&weights[j])) {
                lower(&weights[j], round_down(through));
            }
        }
    }
}

#[inline]
fn load(weight: &AtomicU32) -> f32 {
    f32::from_bits(weight.load(Relaxed))
}

/// Lowers `weight` to `value` if it is above.
#[inline]
pub(crate) fn lower(weight: &AtomicU32, value: f32) {
    // Adding 0 makes a -0 a 0, whose bits order.
    weight.fetch_min((value + 0.0).to_bits(), Relaxed);
}

pub(crate) fn infinite(len: usize) -> Vec<AtomicU32> {
    (0..len)
        .into_par_iter()
        .with_min_len(1 << 14)
        .map(|_| AtomicU32::new(f32::INFINITY.to_bits()))
        .collect()
}

/// The weights whose bits `bits` holds, in the same allocation.
fn weights(bits: Vec<AtomicU32>) -> Vec<f32> {
    let mut bits = std::mem::ManuallyDrop::new(bits);
    let (pointer, len, capacity) = (bits.as_mut_ptr(), bits.len(), bits.capacity());
    // SAFETY: the vector's own parts, given up above. An `AtomicU32` and an
    // `f32` have one size and alignment, and every 32 bits are an `f32`.
    unsafe { Vec::from_raw_parts(pointer.cast::<f32>(), len, capacity) }
}
