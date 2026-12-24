//! Items grouped into buckets by counting them, in parallel: what a sort by
//! bucket would give, for a pass over the items to count them and one to place
//! them.

use super::*;
use std::mem::MaybeUninit;
use std::ops::Range;

/// What [`Buckets`] are filled from: items found on the lines of a layer.
pub(crate) trait BucketSource: Sync {
    type Item: Copy + Send + Sync;

    /// Gives `sink` the items of `lines`, each with its bucket. A second call
    /// gives the same items in the same order.
    fn items(&self, lines: Range<usize>, sink: impl FnMut(usize, Self::Item));
}

/// A source's items, bucket after bucket, each bucket's in line order and, on
/// a line, in the order the source gave them.
pub(crate) struct Buckets<T> {
    items: Vec<T>,
    /// Where each bucket starts in `items`, and the item count.
    starts: Vec<usize>,
}

/// Where a chunk of lines places its next item of a bucket, and where the
/// next chunk's items of that bucket start.
#[derive(Clone, Copy, Default)]
struct Cursor {
    at: usize,
    end: usize,
}

/// The items' memory, handed to every chunk of lines at once.
struct Slots<T>(*mut MaybeUninit<T>);

// SAFETY: `Buckets::fill` writes each slot from one thread only.
unsafe impl<T: Send> Sync for Slots<T> {}

impl<T: Copy + Send + Sync> Buckets<T> {
    /// Groups the items `source` finds on `line_count` lines into
    /// `bucket_count` buckets.
    pub(crate) fn fill(
        line_count: usize,
        bucket_count: usize,
        source: &impl BucketSource<Item = T>,
    ) -> Self {
        // A chunk of lines has a cursor per bucket, so there are only as many
        // as keep the pool busy.
        let threads = rayon::current_num_threads();
        let chunks = if threads == 1 { 1 } else { threads * 4 };
        let chunk_lines = line_count.div_ceil(chunks).max(1);
        let lines_of = |chunk: usize| {
            let first = chunk * chunk_lines;
            first.min(line_count)..(first + chunk_lines).min(line_count)
        };
        let mut cursors = (0..chunks)
            .into_par_iter()
            .map(|chunk| {
                let mut cursors = vec![Cursor::default(); bucket_count];
                source.items(lines_of(chunk), |bucket, _| cursors[bucket].end += 1);
                cursors
            })
            .collect::<Vec<_>>();
        let mut starts = Vec::with_capacity(bucket_count + 1);
        let mut len = 0;
        for bucket in 0..bucket_count {
            starts.push(len);
            for cursors in &mut cursors {
                let count = cursors[bucket].end;
                cursors[bucket] = Cursor {
                    at: len,
                    end: len + count,
                };
                len += count;
            }
        }
        starts.push(len);
        let mut items = Vec::with_capacity(len);
        let slots = Slots(items.spare_capacity_mut().as_mut_ptr());
        cursors
            .par_iter_mut()
            .enumerate()
            .for_each(|(chunk, cursors)| {
                let slots = &slots;
                source.items(lines_of(chunk), |bucket, item| {
                    let cursor = &mut cursors[bucket];
                    assert!(cursor.at < cursor.end, "a source repeats its items");
                    // SAFETY: the cursors' ranges tile the first `len` slots
                    // of the vector's spare capacity, this one is the chunk's
                    // own, and `at` is in it (asserted above) and moves on.
                    unsafe { slots.0.add(cursor.at).write(MaybeUninit::new(item)) };
                    cursor.at += 1;
                });
                assert!(
                    cursors.iter().all(|cursor| cursor.at == cursor.end),
                    "a source repeats its items"
                );
            });
        // SAFETY: every cursor went through its whole range (asserted above),
        // and the ranges tile the first `len` slots.
        unsafe { items.set_len(len) };
        Self { items, starts }
    }

    pub(crate) fn len(&self) -> usize {
        self.starts.len() - 1
    }

    pub(crate) fn bucket(&self, bucket: usize) -> &[T] {
        &self.items[self.starts[bucket]..self.starts[bucket + 1]]
    }
}
