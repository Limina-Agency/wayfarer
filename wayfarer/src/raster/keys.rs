//! Sorting many 64-bit keys that spread evenly over their range.

use rayon::prelude::*;

/// Fewer keys than this are sorted in place.
const FEW: usize = 1 << 14;
/// Keys one parallel task distributes.
const CHUNK: usize = 1 << 16;
/// Keys a bucket gets on average, at least: few enough to sort in a
/// processor's nearest cache.
const PER_BUCKET: usize = 256;
const MAX_BUCKET_BITS: u32 = 12;

/// `keys` in ascending order. Each chunk of keys is distributed over
/// buckets by the keys' leading bits (after the range's own), then each
/// bucket is gathered from the chunks and sorted: two passes over memory
/// instead of a comparison sort's many. Keys that crowd into few buckets
/// only take longer.
pub(crate) fn sort_keys(mut keys: Vec<u64>) -> Vec<u64> {
    if keys.len() < FEW {
        keys.sort_unstable();
        return keys;
    }
    let (least, most) = keys
        .par_iter()
        .with_min_len(CHUNK)
        .map(|key| (*key, *key))
        .reduce(|| (u64::MAX, 0), |a, b| (a.0.min(b.0), a.1.max(b.1)));
    let bucket_bits = (keys.len() / PER_BUCKET).ilog2().min(MAX_BUCKET_BITS);
    let range_bits = u64::BITS - (most - least).leading_zeros();
    let shift = range_bits.saturating_sub(bucket_bits);
    let buckets = ((most - least) >> shift) as usize + 1;
    let bucket_of = |key: u64| ((key - least) >> shift) as usize;
    // Each chunk's keys by bucket, with where each bucket starts.
    let chunks: Vec<(Vec<u64>, Vec<u32>)> = keys
        .par_chunks(CHUNK)
        .map(|chunk| {
            let mut starts = vec![0u32; buckets + 1];
            for key in chunk {
                starts[bucket_of(*key) + 1] += 1;
            }
            for bucket in 0..buckets {
                starts[bucket + 1] += starts[bucket];
            }
            let mut next = starts.clone();
            let mut distributed = vec![0u64; chunk.len()];
            for key in chunk {
                let at = &mut next[bucket_of(*key)];
                distributed[*at as usize] = *key;
                *at += 1;
            }
            (distributed, starts)
        })
        .collect();
    let mut rest = keys.as_mut_slice();
    let mut sorted = Vec::with_capacity(buckets);
    for bucket in 0..buckets {
        let count = chunks
            .iter()
            .map(|(_, starts)| (starts[bucket + 1] - starts[bucket]) as usize)
            .sum();
        let (these, after) = rest.split_at_mut(count);
        sorted.push(these);
        rest = after;
    }
    sorted
        .into_par_iter()
        .enumerate()
        .with_min_len(16)
        .for_each(|(bucket, sorted)| {
            let mut at = 0;
            for (keys, starts) in &chunks {
                let from = &keys[starts[bucket] as usize..starts[bucket + 1] as usize];
                sorted[at..at + from.len()].copy_from_slice(from);
                at += from.len();
            }
            sorted.par_sort_unstable();
        });
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_sort_as_the_standard_sort_does() {
        let mut state = 5u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            state ^ state >> 29
        };
        for count in [0, 1, 100, FEW - 1, FEW, CHUNK + 1, 5 * CHUNK + 77] {
            // Over the whole range, a narrow one far from zero, crowded with
            // one far key, and all the same.
            let whole: Vec<u64> = (0..count).map(|_| next()).collect();
            let narrow = whole.iter().map(|key| (7 << 40) + key % 1_000).collect();
            let crowded = (0..count as u64)
                .map(|key| if key == 3 { u64::MAX } else { key % 777 })
                .collect();
            for keys in [whole, narrow, crowded, vec![9; count]] {
                let mut expected = keys.clone();
                expected.sort_unstable();
                assert!(sort_keys(keys) == expected, "{count} keys");
            }
        }
    }
}
