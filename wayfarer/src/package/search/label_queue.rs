//! The queue of a one-to-all expansion: labels in order of (priority,
//! index), as a binary heap over them pops them, at a fraction of its cost.
//!
//! An isochrone queues every label it makes and pops nearly all of them, and
//! a heap of a million labels misses the cache at every level of every pop.
//! Priorities only grow from the label being expanded, so the queue is cut
//! into buckets of equal width: a label is appended to its bucket's list (a
//! link per label), and only when the search reaches a bucket is it sorted
//! ([`LabelQueue::next_bucket`]). Labels queued into the bucket being
//! expanded, or before it, go to a small heap merged with it, so the order
//! is exact whatever the width; the width only decides the cost.
//!
//! Reaching a whole bucket at once also lets the caller look at all of its
//! labels before the first is expanded: it drops superseded ones, and reads
//! ahead what the others' expansion will.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use super::NO_LABEL;

/// Buckets the expected range of priorities is cut into: a few hundred
/// labels each in the largest isochrones.
const BUCKETS: f64 = 2048.0;
/// Buckets at most: every priority beyond them shares the last.
const MAX_BUCKETS: usize = 1 << 16;
/// Labels handed out at once to read ahead for ([`LabelQueue::next_run`]).
pub(super) const RUN: usize = 32;
/// Labels and buckets a trimmed queue keeps room for.
const KEEP: usize = 1 << 14;

/// A queued label.
#[derive(Debug, Clone, Copy)]
pub(super) struct Queued {
    pub priority: f64,
    pub label: u32,
}

impl Queued {
    /// The order labels are popped in.
    #[inline]
    fn order(&self, other: &Self) -> Ordering {
        self.priority
            .total_cmp(&other.priority)
            .then_with(|| self.label.cmp(&other.label))
    }
}

/// [`Queued`] for a max-heap that pops the first of the order.
#[derive(Debug, Clone, Copy)]
struct Late(Queued);

impl PartialEq for Late {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Late {}
impl PartialOrd for Late {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Late {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.order(&self.0)
    }
}

/// See the module's documentation. The caller owns the labels: their
/// indexes grow by one with each label queued.
#[derive(Default)]
pub(super) struct LabelQueue {
    /// Buckets per unit of priority.
    scale: f64,
    /// The last label queued into each bucket, or [`NO_LABEL`].
    heads: Vec<u32>,
    /// Per label, the one queued into its bucket before it.
    links: Vec<u32>,
    /// The bucket being expanded.
    current: usize,
    /// The labels of the current bucket when it was reached, in order, and
    /// how many of them were popped.
    ready: Vec<Queued>,
    popped: usize,
    /// How many of them [`Self::next_run`] returned.
    announced: usize,
    /// Labels queued into the current bucket (or before it) since.
    late: BinaryHeap<Late>,
}

impl LabelQueue {
    /// Empties the queue for priorities expected up to about `expected`.
    pub(super) fn start(&mut self, expected: f64) {
        self.clear();
        self.scale = if expected > 0.0 && expected.is_finite() {
            BUCKETS / expected
        } else {
            1.0
        };
    }

    pub(super) fn clear(&mut self) {
        self.heads.clear();
        self.links.clear();
        self.current = 0;
        self.ready.clear();
        self.popped = 0;
        self.announced = 0;
        self.late.clear();
    }

    /// Releases what a large search grew beyond a small one's needs.
    pub(super) fn trim(&mut self) {
        self.heads.shrink_to(KEEP);
        self.links.shrink_to(KEEP);
        self.ready.shrink_to(KEEP);
        self.late.shrink_to(KEEP);
    }

    /// Queues the next label (its index is the number queued before it).
    #[inline]
    pub(super) fn push(&mut self, priority: f64) {
        let label = self.links.len() as u32;
        // The cast saturates: an infinite priority lands in the last bucket.
        let bucket = ((priority * self.scale) as usize).min(MAX_BUCKETS - 1);
        if bucket <= self.current {
            self.links.push(NO_LABEL);
            self.late.push(Late(Queued { priority, label }));
            return;
        }
        if bucket >= self.heads.len() {
            self.heads.resize(bucket + 1, NO_LABEL);
        }
        self.links
            .push(std::mem::replace(&mut self.heads[bucket], label));
    }

    /// Pops the first label of the current bucket; `None` when it has no
    /// more ([`Self::next_bucket`] moves on).
    #[inline]
    pub(super) fn pop(&mut self) -> Option<Queued> {
        let ready = self.ready.get(self.popped);
        if let Some(Late(late)) = self.late.peek()
            && ready.is_none_or(|ready| late.order(ready) == Ordering::Less)
        {
            return self.late.pop().map(|Late(queued)| queued);
        }
        let ready = *ready?;
        self.popped += 1;
        Some(ready)
    }

    /// The next labels of the current bucket, up to [`RUN`] of them, once
    /// the last ones returned were popped.
    #[inline]
    pub(super) fn next_run(&mut self) -> Option<&[Queued]> {
        if self.popped < self.announced || self.popped == self.ready.len() {
            return None;
        }
        self.announced = (self.popped + RUN).min(self.ready.len());
        Some(&self.ready[self.popped..self.announced])
    }

    /// Moves on to the next bucket holding labels, once the current one has
    /// none left, and returns its labels in the order they pop.
    /// `priority_of` gives a label's priority again, or `None` to drop it.
    /// `None` when no label is queued.
    pub(super) fn next_bucket(
        &mut self,
        mut priority_of: impl FnMut(u32) -> Option<f64>,
    ) -> Option<&[Queued]> {
        debug_assert!(self.late.is_empty() && self.popped == self.ready.len());
        self.popped = 0;
        self.announced = 0;
        self.ready.clear();
        while self.ready.is_empty() {
            let ahead = self.heads.get(self.current + 1..)?;
            self.current += 1 + ahead.iter().position(|head| *head != NO_LABEL)?;
            let mut label = std::mem::replace(&mut self.heads[self.current], NO_LABEL);
            while label != NO_LABEL {
                if let Some(priority) = priority_of(label) {
                    self.ready.push(Queued { priority, label });
                }
                label = self.links[label as usize];
            }
        }
        self.ready.sort_unstable_by(Queued::order);
        Some(&self.ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The queue pops what a binary heap over (priority, index) does,
    /// whatever the width of its buckets, with labels queued as others are
    /// popped, ties, labels below the current bucket and priorities beyond
    /// the last one.
    #[test]
    fn pops_in_heap_order() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut below = |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let mut queue = LabelQueue::default();
        for expected in [0.0, 0.5, 100.0, 1e4, 1e9, f64::INFINITY] {
            queue.start(expected);
            let mut heap = BinaryHeap::new();
            let mut priorities = Vec::new();
            let mut push = |queue: &mut LabelQueue, heap: &mut BinaryHeap<_>, priority: f64| {
                let label = priorities.len() as u32;
                priorities.push(priority);
                queue.push(priority);
                heap.push(Late(Queued { priority, label }));
                priorities.clone()
            };
            let mut known = Vec::new();
            for _ in 0..20 {
                known = push(&mut queue, &mut heap, below(50) as f64);
            }
            for _ in 0..3000 {
                let popped = loop {
                    if let Some(popped) = queue.pop() {
                        break Some(popped);
                    }
                    let known = &known;
                    if queue
                        .next_bucket(|label| Some(known[label as usize]))
                        .is_none()
                    {
                        break None;
                    }
                };
                let expected = heap.pop().map(|Late(queued)| queued);
                assert_eq!(
                    popped.map(|queued| (queued.priority.to_bits(), queued.label)),
                    expected.map(|queued| (queued.priority.to_bits(), queued.label)),
                );
                let Some(popped) = popped else { break };
                for _ in 0..below(3) {
                    let priority = match below(20) {
                        0 => popped.priority,
                        1 => popped.priority * 0.5,
                        2 => f64::INFINITY,
                        3 => popped.priority + 1e7,
                        _ => popped.priority + below(4000) as f64 / 100.0,
                    };
                    known = push(&mut queue, &mut heap, priority);
                }
            }
        }
    }

    /// Dropped labels are not popped, and a bucket of only dropped ones is
    /// passed over.
    #[test]
    fn drops_labels_at_their_bucket() {
        let mut queue = LabelQueue::default();
        queue.start(2048.0);
        for priority in [5.5, 7.5, 5.25, 9.5] {
            queue.push(priority);
        }
        let keep = |label: u32| [None, None, None, Some(9.5)][label as usize];
        assert_eq!(queue.next_bucket(keep).unwrap().len(), 1);
        assert_eq!(queue.pop().unwrap().label, 3);
        assert!(queue.pop().is_none());
        assert!(queue.next_bucket(keep).is_none());
    }
}
