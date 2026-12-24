//! Asking the system to read parts of a mapped package before they are used
//! (`madvise`), for code that knows which parts those are.
//!
//! A page fault on a cold mapping waits for the disk and reads far around
//! itself (128 KB by default on Linux), which most of a package's arrays
//! don't use. Parts asked for first are read at their own size, many at
//! once, and the faults that follow find them. Nothing here changes what is
//! read from the mapping: a hint that asks for the wrong part costs time
//! only. Packages in memory, and platforms without the hint, ignore it.

use crate::edges::{EdgeDurations, EdgeFields, PackedEdges};
use crate::format::{ColumnPieceKinds, Sections};

/// The least [`ReadAhead::blocks`] asks for: disks read this much in little
/// more time than a page, and neighbouring elements are often used next.
#[cfg(unix)]
const BLOCK_BYTES: usize = 16 << 10;

/// Arrays [`ReadAhead::blocks`] tells apart.
const STREAMS: usize = 24;

/// The first streams, left to callers; [`ReadAhead::node`] uses the others.
pub const CALLER_STREAMS: usize = 4;

/// Hints for one package's mapping ([`crate::format::PackageFile::ahead`]).
pub struct ReadAhead<'f> {
    #[cfg(unix)]
    map: Option<&'f memmap2::Mmap>,
    #[cfg(not(unix))]
    map: std::marker::PhantomData<&'f ()>,
    /// By stream, the last block asked for: walks stay in a block for a
    /// while, and each hint is a system call.
    last: [usize; STREAMS],
}

impl<'f> ReadAhead<'f> {
    #[cfg(unix)]
    pub(crate) fn new(map: Option<&'f memmap2::Mmap>) -> Self {
        Self {
            map,
            last: [usize::MAX; STREAMS],
        }
    }

    #[cfg(not(unix))]
    pub(crate) fn new() -> Self {
        Self {
            map: std::marker::PhantomData,
            last: [usize::MAX; STREAMS],
        }
    }

    /// `slice`'s bytes in the mapping, if it is part of it and not empty.
    #[cfg(unix)]
    fn span<T>(&self, slice: &[T]) -> Option<(&'f memmap2::Mmap, usize, usize)> {
        let map = self.map?;
        let start = (slice.as_ptr() as usize).checked_sub(map.as_ptr() as usize)?;
        let end = start.checked_add(std::mem::size_of_val(slice))?;
        (start < end && end <= map.len()).then_some((map, start, end))
    }

    /// Asks for `slice`, a part of one of the package's sections.
    pub fn range<T>(&self, slice: &[T]) {
        #[cfg(unix)]
        if let Some((map, start, end)) = self.span(slice) {
            let _ = map.advise_range(memmap2::Advice::WillNeed, start, end - start);
        }
        #[cfg(not(unix))]
        let _ = (slice, self.map);
    }

    /// Asks for the blocks that hold `slice`, unless they are the one the
    /// last call for `stream` asked for.
    pub fn blocks<T>(&mut self, stream: usize, slice: &[T]) {
        #[cfg(unix)]
        if let Some((map, start, end)) = self.span(slice) {
            let (first, last) = (start / BLOCK_BYTES, (end - 1) / BLOCK_BYTES);
            if (first, last) == (self.last[stream], self.last[stream]) {
                return;
            }
            self.last[stream] = last;
            let start = first * BLOCK_BYTES;
            let end = ((last + 1) * BLOCK_BYTES).min(map.len());
            let _ = map.advise_range(memmap2::Advice::WillNeed, start, end - start);
        }
        #[cfg(not(unix))]
        let _ = (stream, slice, &self.last);
    }

    /// Asks for `node`'s marks in `kinds`, in the last two streams.
    pub fn kinds(&mut self, kinds: ColumnPieceKinds<'_>, node: u32) {
        for (stream, words) in kinds.words_of(node).into_iter().enumerate() {
            self.blocks(STREAMS - 2 + stream, words);
        }
    }

    /// Asks for what a search reads to settle `node` and to go on over its
    /// edges, whose costs and durations are `cost` and `duration` (by edge).
    pub fn node(&mut self, g: &Sections<'_>, node: u32, cost: &[f32], duration: EdgeDurations<'_>) {
        let at = node as usize;
        let Some(first_out) = g.first_out.get(at..at + 2) else {
            return;
        };
        let mut stream = CALLER_STREAMS;
        let mut next = || {
            stream += 1;
            stream - 1
        };
        self.blocks(next(), first_out);
        self.blocks(next(), part(g.node_source_low, at..at + 1));
        self.blocks(next(), part(g.node_source_high, at..at + 1));
        let edges = first_out[0] as usize..first_out[1] as usize;
        self.blocks(next(), part(g.edge_shared_info, edges.clone()));
        for array in [g.edge_length, cost] {
            self.blocks(next(), part(array, edges.clone()));
        }
        if let EdgeDurations::Wide(duration) = duration {
            self.blocks(next(), part(duration, edges.clone()));
        }
        self.blocks(next(), part(g.heading_start, edges.clone()));
        match &g.edges {
            EdgeFields::Wide(wide) => {
                for array in [wide.target, wide.twin] {
                    self.blocks(next(), part(array, edges.clone()));
                }
                for array in [wide.flags, wide.junction, wide.road_rank] {
                    self.blocks(next(), part(array, edges.clone()));
                }
            }
            EdgeFields::Packed(packed) => {
                let blocks = PackedEdges::blocks_of(edges.clone());
                self.blocks(next(), part(packed.blocks, blocks));
            }
        }
        // The edges' shared infos lie together (each follows its first
        // edge), but for those of twins that came before: the ends do.
        let shared = part(g.edge_shared_info, edges);
        if let (Some(low), Some(high)) = (shared.iter().min(), shared.iter().max()) {
            for shared in [*low as usize, *high as usize] {
                for array in [g.si_way.ids, g.si_attr_class] {
                    self.blocks(next(), part(array, shared..shared + 1));
                }
            }
        }
    }
}

/// `array[range]`, or nothing where the package doesn't have it.
fn part<T>(array: &[T], range: std::ops::Range<usize>) -> &[T] {
    array.get(range).unwrap_or(&[])
}
