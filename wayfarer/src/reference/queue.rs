//! Queue: the searches' priority queue and settled-label bookkeeping.

use std::cmp::Ordering;
use std::collections::{BTreeSet, BinaryHeap};

use rustc_hash::FxHashMap;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Item {
    Label(u32),
    Finish(u32),
}

struct Entry {
    cost: f64,
    seq: u64,
    item: Item,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Entry {
    // Min-heap on (cost, insertion order).
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

#[derive(Default)]
pub(super) struct Queue {
    heap: BinaryHeap<Entry>,
    seq: u64,
}

impl Queue {
    pub(super) fn push(&mut self, cost: f64, item: Item) {
        // A closed barrier closes a transition with an infinite cost.
        if !cost.is_finite() {
            return;
        }
        self.seq += 1;
        self.heap.push(Entry {
            cost,
            seq: self.seq,
            item,
        });
    }

    pub(super) fn pop(&mut self) -> Option<(f64, Item)> {
        self.heap.pop().map(|entry| (entry.cost, entry.item))
    }
}

/// Whether two path costs tie: equal up to floating-point summation order.
fn tie(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

/// Settles each target at its cheapest finish. Finishes that tie go to the
/// path with the fewest edges, then the smallest edge ids, as the compact
/// search breaks ties, so equal-cost paths compare equal more often.
pub(super) struct Settler<P> {
    open: BTreeSet<usize>,
    pending: FxHashMap<usize, (f64, Vec<u64>, P)>,
    paths: Vec<Option<P>>,
}

impl<P> Settler<P> {
    pub(super) fn new(open: BTreeSet<usize>, target_count: usize) -> Self {
        Self {
            open,
            pending: FxHashMap::default(),
            paths: std::iter::repeat_with(|| None).take(target_count).collect(),
        }
    }

    pub(super) fn done(&self) -> bool {
        self.open.is_empty()
    }

    /// The queue has reached `cost`: every pending finish below it, and not
    /// tied with it, is final.
    pub(super) fn advance(&mut self, cost: f64) {
        let settled = self
            .pending
            .iter()
            .filter(|(_, (pending, _, _))| cost > *pending && !tie(cost, *pending))
            .map(|(target, _)| *target)
            .collect::<Vec<_>>();
        for target in settled {
            let (_, _, path) = self.pending.remove(&target).expect("pending target");
            self.paths[target] = Some(path);
            self.open.remove(&target);
        }
    }

    pub(super) fn offer(
        &mut self,
        target: usize,
        cost: f64,
        edge_ids: Vec<u64>,
        path: impl FnOnce() -> P,
    ) {
        if !self.open.contains(&target) {
            return;
        }
        let better = self.pending.get(&target).is_none_or(|(best, ids, _)| {
            tie(cost, *best) && (edge_ids.len(), &edge_ids) < (ids.len(), ids)
        });
        if better {
            self.pending.insert(target, (cost, edge_ids, path()));
        }
    }

    pub(super) fn finish(mut self) -> Vec<Option<P>> {
        for (target, (_, _, path)) in self.pending.drain() {
            self.paths[target] = Some(path);
        }
        self.paths
    }
}
