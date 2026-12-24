//! Sorting across the pool.

use rayon::prelude::*;

/// Sorts `values` across the pool; equal ones end in any order. Alone in its
/// pool, as the compiles of a bundle mostly are, a thread sorts faster with
/// the standard library's sort than with rayon's (by a third for the node ids
/// of a compile).
pub fn par_sort_unstable<T: Ord + Send>(values: &mut [T]) {
    if rayon::current_num_threads() == 1 {
        values.sort_unstable();
    } else {
        values.par_sort_unstable();
    }
}
