//! An extract's road ways and road nodes held compactly, for the passes that
//! read a whole continent's roads at once ([`crate::partition_pbf`],
//! [`crate::split`]): the ways' node refs (and tags, interned) packed as
//! varints, each road node's id in two bytes under a directory of 65,536-id
//! buckets, and its location in a memory-mapped temporary file that the
//! system pages out while other passes need the memory.
//!
//! The road nodes are located in one read of the extract's nodes: held in
//! memory when they fit ([`locate_nodes`]), streamed into a file of their
//! own otherwise ([`stream_node_locations`]), from which passes over the
//! ways fill the refs' locations a range of nodes at a time.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering::Relaxed};

use osm_pbf_ingest::{
    IngestBuildProfile, LocateOptions, NodeBatch, NormalizedNode, NormalizedRelation, Pass2Options,
    Pass2Sink, RelationBatch, RelationMemberType, TagsRef, WayBatch, locate_nodes,
    run_pass2_with_options,
};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

mod kept;

pub(crate) use kept::{KeepRoads, KeptRoads, open_kept_roads};

/// Road nodes located per pass when the memory available is unknown.
pub(crate) const DEFAULT_NODES_PER_PASS: usize = 128 << 20;

/// Ways per block of [`PackedWays`], the unit of parallel decoding.
const WAYS_PER_BLOCK: usize = 1024;
/// Refs in memory at once while [`NodeIds`] is built, two bytes each, unless
/// one bucket of ids has more.
const REFS_PER_PASS: u64 = 512 << 20;

pub(crate) fn put_varint(bytes: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

pub(crate) fn get_varint(bytes: &[u8], at: &mut usize) -> u64 {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = bytes[*at];
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return value;
        }
        shift += 7;
    }
}

pub(crate) fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

pub(crate) fn unzigzag(value: u64) -> i64 {
    (value >> 1) as i64 ^ -((value & 1) as i64)
}

/// Interned strings: ids while building, then the strings by id.
#[derive(Default)]
pub(crate) struct Strings {
    ids: FxHashMap<Box<str>, u32>,
    by_id: Vec<Box<str>>,
}

impl Strings {
    pub(crate) fn id(&mut self, text: &str) -> u32 {
        if let Some(id) = self.ids.get(text) {
            return *id;
        }
        let id = self.ids.len() as u32;
        self.ids.insert(text.into(), id);
        id
    }

    pub(crate) fn finish(&mut self) {
        let mut by_id: Vec<(u32, Box<str>)> = std::mem::take(&mut self.ids)
            .into_iter()
            .map(|(text, id)| (id, text))
            .collect();
        by_id.sort_unstable_by_key(|(id, _)| *id);
        self.by_id = by_id.into_iter().map(|(_, text)| text).collect();
    }

    pub(crate) fn get(&self, id: u32) -> &str {
        &self.by_id[id as usize]
    }
}

/// One way of [`PackedWays`], decoded.
pub(crate) struct Way<'a> {
    pub id: i64,
    pub refs: &'a [i64],
}

/// Ways packed: per way its id (a delta within its block) and its node refs
/// (zigzag deltas); their tags, when kept, out of memory ([`WayTags`]).
pub(crate) struct PackedWays {
    bytes: Vec<u8>,
    block_starts: Vec<u64>,
    /// The refs before each block, for [`WayCoords`].
    ref_starts: Vec<u64>,
    count: usize,
    last_id: i64,
    /// The last way's id, whether the ids came ascending, and the repeats
    /// skipped.
    previous_id: Option<i64>,
    pub ascending: bool,
    pub repeated: usize,
    ref_count: u64,
    min_ref: i64,
    max_ref: i64,
    tags: Option<WayTags>,
}

/// Ways' tags kept in a temporary file: per block of ways, each way's tags
/// ([`put_tags`]), the block deflated.
struct WayTags {
    spill: Spill,
    block: Vec<u8>,
    error: Option<String>,
}

impl WayTags {
    fn flush(&mut self) {
        let deflated = deflate(&self.block);
        self.block.clear();
        if let Err(error) = self.spill.push(&deflated)
            && self.error.is_none()
        {
            self.error = Some(error);
        }
    }
}

/// `bytes` deflated (fast), and back.
pub(crate) fn deflate(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes).expect("deflating to memory");
    encoder.finish().expect("deflating to memory")
}

pub(crate) fn inflate(bytes: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
    use std::io::Read;
    out.clear();
    flate2::read::DeflateDecoder::new(bytes)
        .read_to_end(out)
        .map(|_| ())
        .map_err(|error| format!("a temporary file: {error}"))
}

/// Appends a way's tags: their count, then each key and value with its
/// length.
fn put_tags<'t>(bytes: &mut Vec<u8>, tags: impl Iterator<Item = (&'t str, &'t str)>) {
    let at = bytes.len();
    bytes.push(0);
    let mut count = 0u64;
    for (key, value) in tags {
        for text in [key, value] {
            put_varint(bytes, text.len() as u64);
            bytes.extend_from_slice(text.as_bytes());
        }
        count += 1;
    }
    if count < 0x80 {
        bytes[at] = count as u8;
    } else {
        let mut head = Vec::new();
        put_varint(&mut head, count);
        bytes.splice(at..at + 1, head);
    }
}

/// The end of the way's tags that start at `at` in `bytes` ([`put_tags`]).
pub(crate) fn tags_end(bytes: &[u8], mut at: usize) -> usize {
    let count = get_varint(bytes, &mut at);
    for _ in 0..count * 2 {
        let len = get_varint(bytes, &mut at) as usize;
        at += len;
    }
    at
}

/// The tags of every way in `bytes` ([`put_tags`], one after another),
/// into `out` (cleared) as `(key, value)`, and each way's end in `out`.
pub(crate) fn read_tags<'b>(
    bytes: &'b [u8],
    out: &mut Vec<(&'b str, &'b str)>,
    ends: &mut Vec<usize>,
) {
    out.clear();
    ends.clear();
    let text = |at: &mut usize| -> &'b str {
        let len = get_varint(bytes, at) as usize;
        let start = *at;
        *at += len;
        std::str::from_utf8(&bytes[start..*at]).expect("tags written from strings")
    };
    let mut at = 0;
    while at < bytes.len() {
        let count = get_varint(bytes, &mut at);
        for _ in 0..count {
            let key = text(&mut at);
            let value = text(&mut at);
            out.push((key, value));
        }
        ends.push(out.len());
    }
}

impl PackedWays {
    /// Ways without their tags.
    pub(crate) fn new() -> Self {
        Self {
            bytes: Vec::new(),
            block_starts: Vec::new(),
            ref_starts: Vec::new(),
            count: 0,
            last_id: 0,
            previous_id: None,
            ascending: true,
            repeated: 0,
            ref_count: 0,
            min_ref: i64::MAX,
            max_ref: i64::MIN,
            tags: None,
        }
    }

    /// Ways with their tags, kept in a temporary file in `dir`.
    pub(crate) fn with_tags(dir: &Path) -> Result<Self, String> {
        Ok(Self {
            tags: Some(WayTags {
                spill: Spill::new(dir, "way-tags")?,
                block: Vec::new(),
                error: None,
            }),
            ..Self::new()
        })
    }

    pub(crate) fn push<'t>(
        &mut self,
        id: i64,
        refs: &[i64],
        tags: impl Iterator<Item = (&'t str, &'t str)>,
    ) {
        if let Some(previous) = self.previous_id {
            if id == previous {
                // A way the extract repeats: the first is kept.
                self.repeated += 1;
                return;
            }
            self.ascending &= id > previous;
        }
        self.previous_id = Some(id);
        if self.count.is_multiple_of(WAYS_PER_BLOCK) {
            if self.count > 0
                && let Some(tags) = &mut self.tags
            {
                tags.flush();
            }
            self.block_starts.push(self.bytes.len() as u64);
            self.ref_starts.push(self.ref_count);
            self.last_id = 0;
        }
        self.count += 1;
        put_varint(&mut self.bytes, zigzag(id.wrapping_sub(self.last_id)));
        self.last_id = id;
        put_varint(&mut self.bytes, refs.len() as u64);
        let mut last = 0i64;
        for node in refs {
            put_varint(&mut self.bytes, zigzag(node.wrapping_sub(last)));
            last = *node;
            self.min_ref = self.min_ref.min(*node);
            self.max_ref = self.max_ref.max(*node);
        }
        self.ref_count += refs.len() as u64;
        if let Some(kept) = &mut self.tags {
            put_tags(&mut kept.block, tags);
        }
    }

    /// Done pushing.
    pub(crate) fn finish(&mut self) -> Result<(), String> {
        self.bytes.shrink_to_fit();
        match &mut self.tags {
            Some(tags) => {
                if self.count > 0 {
                    tags.flush();
                }
                tags.error.take().map_or(Ok(()), Err)
            }
            None => Ok(()),
        }
    }

    /// The tags of block `block`'s ways into `out` ([`put_tags`], one after
    /// another); nothing when the tags aren't kept.
    pub(crate) fn block_tags(&self, block: usize, out: &mut Vec<u8>) -> Result<(), String> {
        out.clear();
        let Some(tags) = &self.tags else {
            return Ok(());
        };
        let mut deflated = Vec::new();
        tags.spill.read(block, &mut deflated)?;
        inflate(&deflated, out)
    }

    pub(crate) fn len(&self) -> usize {
        self.count
    }

    pub(crate) fn block_count(&self) -> usize {
        self.block_starts.len()
    }

    /// Every way's refs in all.
    pub(crate) fn ref_count(&self) -> u64 {
        self.ref_count
    }

    /// The positions of block `block`'s refs among every way's, in order.
    pub(crate) fn block_refs(&self, block: usize) -> std::ops::Range<usize> {
        let end = self
            .ref_starts
            .get(block + 1)
            .copied()
            .unwrap_or(self.ref_count);
        self.ref_starts[block] as usize..end as usize
    }

    /// The ways of block `block` in order, with their indices.
    pub(crate) fn each_in_block(&self, block: usize, each: &mut dyn FnMut(usize, Way<'_>)) {
        let mut at = self.block_starts[block] as usize;
        let first = block * WAYS_PER_BLOCK;
        let end = (first + WAYS_PER_BLOCK).min(self.count);
        let mut refs = Vec::new();
        let mut last_id = 0i64;
        for index in first..end {
            let id = last_id.wrapping_add(unzigzag(get_varint(&self.bytes, &mut at)));
            last_id = id;
            let count = get_varint(&self.bytes, &mut at);
            refs.clear();
            let mut last = 0i64;
            for _ in 0..count {
                last = last.wrapping_add(unzigzag(get_varint(&self.bytes, &mut at)));
                refs.push(last);
            }
            each(index, Way { id, refs: &refs });
        }
    }
}

/// A [`Pass2Sink`] that packs the ways it is given.
pub(crate) struct WaySink<'a, 'r> {
    pub ways: &'a mut PackedWays,
    /// Relations, when wanted.
    pub on_relations: Option<&'r mut dyn FnMut(RelationBatch)>,
}

impl Pass2Sink for WaySink<'_, '_> {
    fn on_relation_batch(&mut self, batch: RelationBatch) -> Result<(), String> {
        if let Some(on_relations) = self.on_relations.as_mut() {
            on_relations(batch);
        }
        Ok(())
    }

    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        for way in &batch.ways {
            self.ways.push(way.way_id, &way.node_ids, way.tags.iter());
        }
        Ok(())
    }

    fn on_node_batch(&mut self, _batch: NodeBatch) -> Result<(), String> {
        Ok(())
    }
}

/// Whether a relation can supply restrictions, routes or lane connectivity to a road way.
pub(crate) fn is_kept_relation(relation: &NormalizedRelation) -> bool {
    matches!(
        relation.tags.get("type"),
        Some("restriction" | "route" | "connectivity")
    ) && relation
        .members
        .iter()
        .any(|member| member.member_type == RelationMemberType::Way)
}

/// Reads the road ways of `input` (the compile's own filter) into `ways`,
/// relations to `on_relations` when given.
pub(crate) fn read_road_ways(
    input: &Path,
    threads: usize,
    ways: &mut PackedWays,
    on_relations: Option<&mut dyn FnMut(RelationBatch)>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(), String> {
    let mut options = Pass2Options::new()
        .worker_threads(threads)
        .skip_nodes()
        .keep_ways(|tags| crate::is_road_way(tags));
    if on_relations.is_none() {
        options = options.skip_relations();
    }
    run_pass2_with_options(
        input,
        IngestBuildProfile::DesktopFull,
        options,
        &mut WaySink {
            ways: &mut *ways,
            on_relations,
        },
        |_| {},
        cancelled,
    )?;
    ways.finish()
}

/// The distinct node ids of a set of ways, ascending, two bytes each: the
/// low 16 bits per id, and per bucket of 65,536 ids where its ids start.
pub(crate) struct NodeIds {
    first_bucket: i64,
    starts: Vec<u32>,
    low: Vec<u16>,
}

impl NodeIds {
    pub(crate) fn len(&self) -> usize {
        self.low.len()
    }

    /// The position of `id`, when it is one of the ids.
    pub(crate) fn index_of(&self, id: i64) -> Option<usize> {
        let bucket = usize::try_from((id >> 16) - self.first_bucket).ok()?;
        let (start, end) = (
            *self.starts.get(bucket)? as usize,
            *self.starts.get(bucket + 1)? as usize,
        );
        let low = id as u16;
        self.low[start..end]
            .binary_search(&low)
            .ok()
            .map(|at| start + at)
    }

    /// The id at position `at`.
    pub(crate) fn id_at(&self, at: usize) -> i64 {
        let bucket = self.starts.partition_point(|start| *start as usize <= at) - 1;
        ((self.first_bucket + bucket as i64) << 16) | i64::from(self.low[at])
    }

    /// A reader for ascending ids, such as a sorted block's nodes: it
    /// answers as [`NodeIds::index_of`] does, stepping on from the last id
    /// instead of searching while the ids stay in one bucket.
    pub(crate) fn cursor(&self) -> NodeIdsCursor<'_> {
        NodeIdsCursor {
            ids: self,
            bucket: usize::MAX,
            at: 0,
            end: 0,
        }
    }

    /// The ids at positions `range`, in order.
    pub(crate) fn ids(&self, range: std::ops::Range<usize>) -> Vec<i64> {
        let mut out = Vec::with_capacity(range.len());
        if range.is_empty() {
            return out;
        }
        let mut bucket = self
            .starts
            .partition_point(|start| *start as usize <= range.start)
            - 1;
        for at in range {
            while self.starts[bucket + 1] as usize <= at {
                bucket += 1;
            }
            out.push(((self.first_bucket + bucket as i64) << 16) | i64::from(self.low[at]));
        }
        out
    }
}

/// [`NodeIds::index_of`] for many ids at a time, such as the refs of every
/// way. A continent's ids fill gigabytes and a third of the refs are far
/// from the one before, so nearly all of a lookup is waiting for memory: a
/// second directory, of cells of 1,024 ids, leaves a search a cache line or
/// two, and looking a batch up one step at a time lets the processor wait
/// for several at once.
pub(crate) struct NodeFinder<'a> {
    ids: &'a NodeIds,
    /// Where each cell's ids start.
    fine: Vec<u32>,
}

/// Ids per cell of a [`NodeFinder`] (a divisor of a bucket's), as a shift.
const FINE_SHIFT: u32 = 10;

impl<'a> NodeFinder<'a> {
    pub(crate) fn new(ids: &'a NodeIds) -> Self {
        const CELLS: usize = 1 << (16 - FINE_SHIFT);
        let buckets = ids.starts.len().saturating_sub(1);
        let mut fine = vec![0u32; buckets * CELLS + 1];
        fine.par_chunks_exact_mut(CELLS)
            .zip(ids.starts.par_windows(2))
            .for_each(|(cells, range)| {
                let low = &ids.low[range[0] as usize..range[1] as usize];
                let mut at = 0;
                for (cell, start) in cells.iter_mut().enumerate() {
                    at += low[at..]
                        .iter()
                        .take_while(|low| usize::from(**low >> FINE_SHIFT) < cell)
                        .count();
                    *start = range[0] + at as u32;
                }
            });
        fine[buckets * CELLS] = ids.low.len() as u32;
        Self { ids, fine }
    }

    /// The position of each of `wanted`, all of them ids there are, into
    /// `out` (cleared).
    pub(crate) fn indices_of(&self, wanted: &[i64], out: &mut Vec<u32>) {
        out.clear();
        let first_cell = self.ids.first_bucket << (16 - FINE_SHIFT);
        let mut ranges = [(0u32, 0u32); 512];
        for wanted in wanted.chunks(ranges.len()) {
            for (id, range) in wanted.iter().zip(&mut ranges) {
                let cell = ((id >> FINE_SHIFT) - first_cell) as usize;
                *range = (self.fine[cell], self.fine[cell + 1]);
            }
            out.extend(wanted.iter().zip(&ranges).map(|(id, (start, end))| {
                let low = &self.ids.low[*start as usize..*end as usize];
                let at = low.partition_point(|low| *low < *id as u16);
                assert!(low[at] == *id as u16, "node {id} is no road node");
                start + at as u32
            }));
        }
    }
}

/// Calls `each(bucket, refs)` with every run of refs in one bucket of 65,536
/// ids of the ways of `blocks`, in order. A way's nodes mostly share a
/// bucket, so there are far fewer runs than refs.
fn each_bucket_run(
    ways: &PackedWays,
    blocks: std::ops::Range<usize>,
    mut each: impl FnMut(usize, &[i64]),
) {
    let first_bucket = ways.min_ref >> 16;
    for block in blocks {
        ways.each_in_block(block, &mut |_, way| {
            for run in way.refs.chunk_by(|a, b| a >> 16 == b >> 16) {
                each(((run[0] >> 16) - first_bucket) as usize, run);
            }
        });
    }
}

/// See [`NodeIds::cursor`].
pub(crate) struct NodeIdsCursor<'a> {
    ids: &'a NodeIds,
    /// The bucket of the last id sought (`usize::MAX`: none yet), and the
    /// positions of its ids still ahead.
    bucket: usize,
    at: usize,
    end: usize,
}

impl NodeIdsCursor<'_> {
    /// The position of `id`, when it is one of the ids. Ids sought must not
    /// decrease.
    pub(crate) fn seek(&mut self, id: i64) -> Option<usize> {
        let ids = self.ids;
        let bucket = usize::try_from((id >> 16) - ids.first_bucket).ok()?;
        let low = id as u16;
        if bucket != self.bucket {
            let (start, end) = (
                *ids.starts.get(bucket)? as usize,
                *ids.starts.get(bucket + 1)? as usize,
            );
            self.bucket = bucket;
            self.at = start + ids.low[start..end].partition_point(|&other| other < low);
            self.end = end;
        } else {
            while self.at < self.end && ids.low[self.at] < low {
                self.at += 1;
            }
        }
        (self.at < self.end && ids.low[self.at] == low).then_some(self.at)
    }
}

/// The distinct node ids of `ways`, and per position whether the ways refer
/// to it more than once.
pub(crate) fn road_node_ids(ways: &PackedWays) -> (NodeIds, Vec<u64>) {
    node_ids_in_passes(ways, REFS_PER_PASS)
}

/// [`road_node_ids`], with at most about `refs_per_pass` refs in memory at
/// once. The refs are counted per bucket of 65,536 ids, then put (their low
/// 16 bits) into their buckets one range of buckets per pass, and each bucket
/// is left with its distinct ids by marking them in a bit set. Every share of
/// the ways has its own counts, and from them its own places in each bucket,
/// so no thread waits for another's.
fn node_ids_in_passes(ways: &PackedWays, refs_per_pass: u64) -> (NodeIds, Vec<u64>) {
    let mut ids = NodeIds {
        first_bucket: 0,
        starts: vec![0],
        low: Vec::new(),
    };
    if ways.ref_count == 0 {
        return (ids, Vec::new());
    }
    ids.first_bucket = ways.min_ref >> 16;
    let buckets = ((ways.max_ref >> 16) - ids.first_bucket + 1) as usize;
    let blocks_a_share = ways
        .block_count()
        .div_ceil(rayon::current_num_threads() * 4);
    let mut shares: Vec<(std::ops::Range<usize>, Vec<u32>)> = (0..ways.block_count())
        .into_par_iter()
        .step_by(blocks_a_share)
        .map(|from| {
            let blocks = from..(from + blocks_a_share).min(ways.block_count());
            let mut counts = vec![0u32; buckets];
            each_bucket_run(ways, blocks.clone(), |bucket, run| {
                counts[bucket] += run.len() as u32;
            });
            (blocks, counts)
        })
        .collect();
    // Room for every ref: the part that repeats would fill is never touched.
    ids.low.reserve_exact(ways.ref_count as usize);
    ids.starts.reserve_exact(buckets + 1);
    let mut shared: Vec<AtomicU64> = Vec::new();
    let mut from = 0;
    while from < buckets {
        // Where each bucket's refs start in this pass's, and the end; and in
        // place of each share's counts, where its own start in the bucket.
        let mut starts = vec![0u64];
        let mut to = from;
        while to < buckets {
            let start = starts[to - from];
            let count: u64 = shares.iter().map(|(_, counts)| u64::from(counts[to])).sum();
            if to > from && start + count > refs_per_pass {
                break;
            }
            let mut before = 0;
            for (_, counts) in &mut shares {
                before += std::mem::replace(&mut counts[to], before);
            }
            starts.push(start + count);
            to += 1;
        }
        let refs: Vec<AtomicU16> = (0..starts[to - from]).map(|_| AtomicU16::new(0)).collect();
        shares.par_iter_mut().for_each(|(blocks, next)| {
            each_bucket_run(ways, blocks.clone(), |bucket, run| {
                if (from..to).contains(&bucket) {
                    let at = starts[bucket - from] as usize + next[bucket] as usize;
                    next[bucket] += run.len() as u32;
                    for (slot, id) in refs[at..at + run.len()].iter().zip(run) {
                        slot.store(*id as u16, Relaxed);
                    }
                }
            });
        });
        // Each bucket's distinct ids to its front, ascending, and behind them
        // the ones that repeat, for which the repeats leave room.
        let bucket_refs = |bucket: usize| {
            &refs[starts[bucket - from] as usize..starts[bucket - from + 1] as usize]
        };
        let distinct: Vec<(u32, u32)> = (from..to)
            .into_par_iter()
            .map_init(
                || (vec![0u64; 1024], vec![0u64; 1024]),
                |(seen, again), bucket| keep_distinct(bucket_refs(bucket), seen, again),
            )
            .collect();
        let before = ids.low.len();
        let mut pieces = Vec::with_capacity(distinct.len());
        let mut end = before;
        for (distinct, repeated) in distinct {
            pieces.push((end, distinct as usize, repeated as usize));
            end += distinct as usize;
            ids.starts.push(end as u32);
        }
        ids.low.resize(end, 0);
        shared.resize_with(end.div_ceil(64), || AtomicU64::new(0));
        let mut rest = &mut ids.low[before..];
        let pieces: Vec<_> = pieces
            .into_iter()
            .map(|(start, distinct, repeated)| {
                let (low, after) = std::mem::take(&mut rest).split_at_mut(distinct);
                rest = after;
                (start, low, repeated)
            })
            .collect();
        pieces
            .into_par_iter()
            .enumerate()
            .for_each(|(at, (start, low, repeated))| {
                let (distinct, again) = bucket_refs(from + at).split_at(low.len());
                let mut again = again[..repeated].iter().map(|slot| slot.load(Relaxed));
                let mut next = again.next();
                for (at, (low, slot)) in (start..).zip(low.iter_mut().zip(distinct)) {
                    *low = slot.load(Relaxed);
                    if next == Some(*low) {
                        shared[at / 64].fetch_or(1 << (at % 64), Relaxed);
                        next = again.next();
                    }
                }
            });
        from = to;
    }
    // One more end than there are buckets: the kept roads' format has it.
    ids.starts.push(ids.low.len() as u32);
    ids.low.shrink_to_fit();
    let shared = shared.into_iter().map(AtomicU64::into_inner).collect();
    (ids, shared)
}

/// Leaves in `slots` its distinct values, ascending, and behind them the ones
/// it held more than once, ascending: how many of each. `seen` and `again`
/// are bit sets of all values, empty before and after.
fn keep_distinct(slots: &[AtomicU16], seen: &mut [u64], again: &mut [u64]) -> (u32, u32) {
    if slots.is_empty() {
        return (0, 0);
    }
    for slot in slots {
        let low = slot.load(Relaxed);
        let (word, bit) = (usize::from(low / 64), 1u64 << (low % 64));
        again[word] |= seen[word] & bit;
        seen[word] |= bit;
    }
    let mut at = 0;
    let mut take = |marks: &mut [u64]| {
        let before = at;
        for (word, marks) in marks.iter_mut().enumerate() {
            while *marks != 0 {
                let low = word * 64 + marks.trailing_zeros() as usize;
                slots[at].store(low as u16, Relaxed);
                at += 1;
                *marks &= *marks - 1;
            }
        }
        (at - before) as u32
    };
    (take(seen), take(again))
}

const MISSING_BYTES: [u8; 8] = {
    let missing = i32::MIN.to_le_bytes();
    [
        missing[0], missing[1], missing[2], missing[3], missing[0], missing[1], missing[2],
        missing[3],
    ]
};

/// A temporary file of `len` eight-byte location slots in `dir`,
/// memory-mapped; removed when its [`TempSlots`] is dropped.
struct TempSlots {
    map: memmap2::MmapMut,
    path: PathBuf,
    _file: File,
    /// Whether the file goes when dropped.
    remove: bool,
}

impl TempSlots {
    /// Every slot missing ([`slot_location`]).
    fn new(len: usize, dir: &Path, name: &str) -> Result<Self, String> {
        let mut slots = Self::sparse(len, dir, name)?;
        slots.map.par_chunks_mut(1 << 20).for_each(|chunk| {
            for slot in chunk.chunks_mut(8) {
                slot.copy_from_slice(&MISSING_BYTES);
            }
        });
        Ok(slots)
    }

    /// Every slot zero, and no page of the file written until a slot is:
    /// for a caller that tracks which slots it set.
    fn sparse(len: usize, dir: &Path, name: &str) -> Result<Self, String> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let path = dir.join(format!(
            "wayfarer-{name}-{}-{unique}.tmp",
            std::process::id()
        ));
        let failed = |error: std::io::Error| format!("{}: {error}", path.display());
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(failed)?;
        file.set_len((len.max(1) * 8) as u64).map_err(failed)?;
        // SAFETY: the file is this process's own, created above, and nothing
        // else maps or resizes it.
        let map = unsafe { memmap2::MmapMut::map_mut(&file) }.map_err(failed)?;
        Ok(Self {
            map,
            path,
            _file: file,
            remove: true,
        })
    }

    /// The `len` slots a kept file at `path` holds ([`TempSlots::keep_as`]),
    /// memory-mapped; the file stays when dropped.
    fn open(path: &Path, len: usize) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("{}: {error}", path.display());
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(failed)?;
        let file_len = file.metadata().map_err(failed)?.len();
        if file_len != (len.max(1) * 8) as u64 {
            return Err(format!(
                "{}: {file_len} bytes, not the {} of {len} refs",
                path.display(),
                len.max(1) * 8
            ));
        }
        // SAFETY: a file the partition left for this process, which nothing
        // else maps or resizes meanwhile.
        let map = unsafe { memmap2::MmapMut::map_mut(&file) }.map_err(failed)?;
        Ok(Self {
            map,
            path: path.to_path_buf(),
            _file: file,
            remove: false,
        })
    }

    /// Keeps the file, unmapped and closed, as `to`.
    fn keep_as(mut self, to: &Path) -> Result<(), String> {
        self.remove = false;
        let from = std::mem::take(&mut self.path);
        drop(self);
        std::fs::rename(&from, to).map_err(|error| format!("{}: {error}", to.display()))
    }
}

impl Drop for TempSlots {
    fn drop(&mut self) {
        if self.remove {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The location in a slot of [`TempSlots`], `None` when missing.
pub(crate) fn slot_location(slot: &[u8]) -> Option<(i32, i32)> {
    if slot == MISSING_BYTES {
        return None;
    }
    let lat = i32::from_le_bytes(slot[0..4].try_into().expect("four bytes"));
    let lng = i32::from_le_bytes(slot[4..8].try_into().expect("four bytes"));
    Some((lat, lng))
}

/// Writes a location into a slot of [`TempSlots`].
fn set_slot(slot: &mut [u8], lat: i32, lng: i32) {
    slot[0..4].copy_from_slice(&lat.to_le_bytes());
    slot[4..8].copy_from_slice(&lng.to_le_bytes());
}

/// Bytes a road node takes while a pass locates it, about (its id, its
/// location and the lookup's share), with a margin: Europe's partition
/// measured 17.
const LOCATE_BYTES_PER_NODE: u64 = 20;
/// Bytes a road node takes while a pass fills its refs from the streamed
/// locations ([`stream_node_locations`]), about: its slot of the mapped
/// locations file, with a margin. The ids are in memory already.
const FILL_BYTES_PER_NODE: u64 = 10;
/// Road nodes a pass sized by the memory available locates at least.
const MIN_NODES_PER_PASS: usize = 16 << 20;

/// The road nodes a pass can locate in the memory this process can still
/// take ([`crate::memory::memory_available`], which counts the page cache
/// the system can reclaim, such as the locations file's): six tenths of it,
/// at `bytes_per_node` each.
fn nodes_per_pass_available(bytes_per_node: u64) -> Option<usize> {
    let bytes = crate::memory::memory_available()?;
    let nodes = bytes / 10 * 6 / bytes_per_node;
    Some((nodes as usize).max(MIN_NODES_PER_PASS))
}

/// Every way's refs' locations, in the order of [`PackedWays`]' refs, in a
/// memory-mapped temporary file (8 bytes a ref): read in step with the ways,
/// never by node, so that a pass over the ways reads it in order.
pub(crate) struct WayCoords {
    slots: TempSlots,
    /// The ids of the road nodes the extract holds no location for,
    /// ascending; empty when read back from a kept file.
    pub missing: Vec<i64>,
}

impl WayCoords {
    /// Sorts the ids the passes found no location for, each once.
    fn sort_missing(&mut self) {
        self.missing.par_sort_unstable();
        self.missing.dedup();
    }

    /// Keeps the refs' locations as the file `to`, for [`WayCoords::open`].
    pub(crate) fn keep_as(self, to: &Path) -> Result<(), String> {
        self.slots.keep_as(to)
    }

    /// The refs' locations of `ways` that [`WayCoords::keep_as`] kept at
    /// `path`; the file stays.
    pub(crate) fn open(path: &Path, ways: &PackedWays) -> Result<Self, String> {
        Ok(Self {
            slots: TempSlots::open(path, ways.ref_count() as usize)?,
            missing: Vec::new(),
        })
    }

    /// The slots of block `block` of `ways`, one per ref
    /// ([`slot_location`]).
    pub(crate) fn block<'s>(&'s self, ways: &PackedWays, block: usize) -> &'s [u8] {
        let refs = ways.block_refs(block);
        &self.slots.map[refs.start * 8..refs.end * 8]
    }

    /// Calls `each` with every way of block `block` of `ways` (its index,
    /// the way, and its refs' slots), in order.
    pub(crate) fn each_in_block(
        &self,
        ways: &PackedWays,
        block: usize,
        each: &mut dyn FnMut(usize, Way<'_>, &[u8]),
    ) {
        let slots = self.block(ways, block);
        let mut at = 0;
        ways.each_in_block(block, &mut |index, way| {
            let end = at + way.refs.len() * 8;
            each(index, way, &slots[at..end]);
            at = end;
        });
    }

    /// Every way of `ways` with its refs' slots, folded in parallel by
    /// block and merged in block order.
    pub(crate) fn fold<T: Send>(
        &self,
        ways: &PackedWays,
        init: impl Fn() -> T + Sync + Send,
        each: impl Fn(&mut T, Way<'_>, &[u8]) + Sync + Send,
        merge: impl Fn(T, T) -> T + Sync + Send,
    ) -> T {
        (0..ways.block_count())
            .into_par_iter()
            .fold(&init, |mut acc, block| {
                self.each_in_block(ways, block, &mut |_, way, slots| each(&mut acc, way, slots));
                acc
            })
            .reduce(&init, &merge)
    }
}

/// The test of the tagged nodes a read of the nodes keeps, over the tags
/// borrowed from the block.
pub(crate) type NodeFilter = fn(&TagsRef<'_>) -> bool;

/// What the tagged nodes a locate pass keeps hold until it ends, per road
/// node of the extract (not of the pass): the pass keeps every tagged node
/// the filter accepts, road node or not, with all its tags (Europe: about
/// 2.3 GiB for 809 M road nodes, so 3 bytes), with a margin.
const LOCATE_TAGS_BYTES_PER_ROAD_NODE: u64 = 4;

/// Locates the refs of `ways` (whose distinct nodes are `ids`) in `input`
/// into a [`WayCoords`] in `dir`, and with `keep` also returns the tagged
/// road nodes it accepts, from the same read of the nodes.
///
/// When every road node fits in one pass (at most `nodes_per_pass`, or
/// `None`: as many as the memory available holds), with the tagged nodes
/// the read then holds when they are kept (always, on an extract the size of
/// a country), one [`locate_nodes`] read holds their locations in memory and
/// one pass over the ways fills the refs. Otherwise the extract's nodes are
/// read once, streamed ([`stream_node_locations`]), into a mapped file of
/// the road nodes' locations, and each pass fills the refs of a range of
/// those nodes from it: a continent no longer decodes its node blobs once
/// per pass, nor once more for its tagged nodes. Either way each pass over
/// the ways writes the refs' file in order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn locate_way_refs(
    input: &Path,
    ids: &NodeIds,
    ways: &PackedWays,
    threads: usize,
    dir: &Path,
    nodes_per_pass: Option<usize>,
    keep: Option<NodeFilter>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(WayCoords, Option<TaggedNodes>), String> {
    let per_pass = |bytes_per_node| {
        nodes_per_pass
            .or_else(|| nodes_per_pass_available(bytes_per_node))
            .unwrap_or(DEFAULT_NODES_PER_PASS)
            .max(1)
    };
    let mut coords = WayCoords {
        slots: TempSlots::new(ways.ref_count() as usize, dir, "refs")?,
        missing: Vec::new(),
    };
    if ids.len() == 0 {
        return Ok((coords, keep.map(|_| TaggedNodes::default())));
    }
    // The pass nodes the tagged nodes a locate read keeps take the place of.
    let tags_nodes = match keep {
        Some(_) => (ids.len() as u64 * LOCATE_TAGS_BYTES_PER_ROAD_NODE)
            .div_ceil(LOCATE_BYTES_PER_NODE) as usize,
        None => 0,
    };
    if ids.len() + tags_nodes <= per_pass(LOCATE_BYTES_PER_NODE) {
        let mut options = LocateOptions::new().worker_threads(threads);
        if let Some(keep) = keep {
            options = options.keep_nodes(keep);
        }
        let mut located = locate_nodes(
            input,
            IngestBuildProfile::DesktopFull,
            ids.ids(0..ids.len()),
            options,
            |_| {},
            cancelled,
        )?;
        if cancelled() {
            return Err("cancelled".into());
        }
        let tagged = keep
            .map(|_| TaggedNodes::of_road_nodes(ids, std::mem::take(&mut located.tagged_nodes)));
        let locations = &located.locations;
        fill_way_refs(&mut coords, ways, i64::MIN, i64::MAX, |id| {
            locations.get_decimicro(id)
        });
        coords.sort_missing();
        return Ok((coords, tagged));
    }
    let (nodes, tagged) = stream_node_locations(input, ids, threads, dir, keep, cancelled)?;
    let mut start = 0;
    while start < ids.len() {
        if cancelled() {
            return Err("cancelled".into());
        }
        let end = (start + per_pass(FILL_BYTES_PER_NODE)).min(ids.len());
        let (low, high) = (ids.id_at(start), ids.id_at(end - 1));
        fill_way_refs(&mut coords, ways, low, high, |id| {
            nodes.get(ids.index_of(id)?)
        });
        start = end;
    }
    coords.sort_missing();
    Ok((coords, keep.map(|_| tagged)))
}

/// Writes the location `locate` gives each ref of `ways` whose node id is
/// in `low..=high` into its slot of `coords`, in one pass over the ways,
/// in parallel by block.
fn fill_way_refs(
    coords: &mut WayCoords,
    ways: &PackedWays,
    low: i64,
    high: i64,
    locate: impl Fn(i64) -> Option<(i32, i32)> + Sync,
) {
    let mut rest: &mut [u8] = &mut coords.slots.map;
    let mut blocks = Vec::with_capacity(ways.block_count());
    for block in 0..ways.block_count() {
        let (head, tail) = std::mem::take(&mut rest).split_at_mut(ways.block_refs(block).len() * 8);
        blocks.push(head);
        rest = tail;
    }
    let missing = blocks
        .into_par_iter()
        .enumerate()
        .flat_map_iter(|(block, slots)| {
            let (mut at, mut missing) = (0, Vec::new());
            ways.each_in_block(block, &mut |_, way| {
                for id in way.refs {
                    if (low..=high).contains(id) {
                        let slot = &mut slots[at..at + 8];
                        if let Some((lat, lng)) = locate(*id) {
                            set_slot(slot, lat, lng);
                        }
                        if slot_location(slot).is_none() {
                            missing.push(*id);
                        }
                    }
                    at += 8;
                }
            });
            missing
        });
    coords.missing.par_extend(missing);
}

/// The road nodes' locations by position in [`NodeIds`], in a sparse
/// memory-mapped temporary file (8 bytes a node), with a bit per node for
/// those the extract holds.
pub(crate) struct NodeLocations {
    slots: TempSlots,
    found: Vec<u64>,
}

impl NodeLocations {
    /// The location of the road node at position `at`, when located.
    pub(crate) fn get(&self, at: usize) -> Option<(i32, i32)> {
        if self.found.get(at / 64)? & (1 << (at % 64)) == 0 {
            return None;
        }
        let slot = &self.slots.map[at * 8..at * 8 + 8];
        Some((
            i32::from_le_bytes(slot[0..4].try_into().expect("four bytes")),
            i32::from_le_bytes(slot[4..8].try_into().expect("four bytes")),
        ))
    }

    /// Records the location at `at` unless one is there already: a file
    /// that repeats a node keeps its first in file order, as
    /// [`locate_nodes`] does.
    fn set_first(&mut self, at: usize, lat: i32, lng: i32) {
        let (word, bit) = (at / 64, 1u64 << (at % 64));
        if self.found[word] & bit == 0 {
            self.found[word] |= bit;
            set_slot(&mut self.slots.map[at * 8..at * 8 + 8], lat, lng);
        }
    }
}

/// The locations of the road nodes `ids` in `input`, in one streamed read of
/// its nodes ([`osm_pbf_ingest::stream_node_locations`]), into a
/// [`NodeLocations`] in `dir`; and the tagged road nodes `keep` accepts
/// (empty without it).
/// Each block's nodes are merged against the ids as the read hands them
/// over, so nothing but the road nodes' slots is kept: where
/// [`locate_nodes`] holds 16 bytes a node in memory for the pass (and the
/// ids again, 8 bytes each), this holds 8 in a file the system can page out,
/// and a continent needs one read of its nodes instead of one per pass.
pub(crate) fn stream_node_locations(
    input: &Path,
    ids: &NodeIds,
    threads: usize,
    dir: &Path,
    keep: Option<NodeFilter>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(NodeLocations, TaggedNodes), String> {
    let mut nodes = NodeLocations {
        slots: TempSlots::sparse(ids.len(), dir, "nodes")?,
        found: vec![0; ids.len().div_ceil(64)],
    };
    let mut tagged = TaggedNodes::default();
    let mut options = LocateOptions::new().worker_threads(threads);
    if let Some(keep) = keep {
        options = options.keep_nodes(keep);
    }
    osm_pbf_ingest::stream_node_locations(
        input,
        IngestBuildProfile::DesktopFull,
        options,
        |block| {
            // A block's nodes come sorted by id: merged against the ids.
            let mut cursor = ids.cursor();
            for &(id, lat, lng) in &block.nodes {
                if let Some(at) = cursor.seek(id) {
                    nodes.set_first(at, lat, lng);
                }
            }
            for node in &block.tagged_nodes {
                if let Some(at) = ids.index_of(node.node_id) {
                    tagged.push(at, node.tags.iter());
                }
            }
            Ok(())
        },
        |_| {},
        cancelled,
    )?;
    tagged.finish();
    Ok((nodes, tagged))
}

/// Blocks of bytes written in order to a temporary file in a directory and
/// read back by block (removed when dropped): what a pass over the ways
/// leaves for a later one, out of memory.
pub(crate) struct Spill {
    file: File,
    path: PathBuf,
    starts: Vec<u64>,
    len: u64,
    /// Whether the file goes when dropped.
    remove: bool,
}

impl Spill {
    pub(crate) fn new(dir: &Path, name: &str) -> Result<Self, String> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let path = dir.join(format!(
            "wayfarer-{name}-{}-{unique}.tmp",
            std::process::id()
        ));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self {
            file,
            path,
            starts: Vec::new(),
            len: 0,
            remove: true,
        })
    }

    /// The blocks a kept file at `path` holds ([`Spill::keep_as`]), starting
    /// at `starts`; read only, and the file stays when dropped.
    fn open(path: &Path, starts: Vec<u64>, len: u64) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("{}: {error}", path.display());
        let file = File::open(path).map_err(failed)?;
        let file_len = file.metadata().map_err(failed)?.len();
        if file_len != len || starts.last().is_some_and(|start| *start > len) {
            return Err(format!(
                "{}: {file_len} bytes, not the {len} written",
                path.display()
            ));
        }
        Ok(Self {
            file,
            path: path.to_path_buf(),
            starts,
            len,
            remove: false,
        })
    }

    /// Keeps the file, closed, as `to`: its blocks' starts and its length.
    fn keep_as(mut self, to: &Path) -> Result<(Vec<u64>, u64), String> {
        self.remove = false;
        let from = std::mem::take(&mut self.path);
        let kept = (std::mem::take(&mut self.starts), self.len);
        drop(self);
        std::fs::rename(&from, to).map_err(|error| format!("{}: {error}", to.display()))?;
        Ok(kept)
    }

    /// Appends the next block.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<(), String> {
        use std::io::Write;
        self.starts.push(self.len);
        (&self.file)
            .write_all(bytes)
            .map_err(|error| format!("{}: {error}", self.path.display()))?;
        self.len += bytes.len() as u64;
        Ok(())
    }

    pub(crate) fn block_count(&self) -> usize {
        self.starts.len()
    }

    /// Block `block`'s bytes into `out`.
    pub(crate) fn read(&self, block: usize, out: &mut Vec<u8>) -> Result<(), String> {
        let start = self.starts[block];
        let end = self.starts.get(block + 1).copied().unwrap_or(self.len);
        out.clear();
        out.resize((end - start) as usize, 0);
        read_at(&self.file, out, start).map_err(|error| format!("{}: {error}", self.path.display()))
    }
}

#[cfg(unix)]
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buffer, offset)
}

#[cfg(windows)]
fn read_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buffer.is_empty() {
        let read = file.seek_read(buffer, offset)?;
        if read == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buffer = &mut buffer[read..];
        offset += read as u64;
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = file;
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buffer)
}

impl Drop for Spill {
    fn drop(&mut self) {
        if self.remove {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Tagged road nodes, by position in [`NodeIds`] (ascending), their tags
/// interned.
#[derive(Default)]
pub(crate) struct TaggedNodes {
    at: Vec<u32>,
    starts: Vec<u32>,
    bytes: Vec<u8>,
    pub strings: Strings,
}

impl TaggedNodes {
    fn push<'t>(&mut self, at: usize, tags: impl Iterator<Item = (&'t str, &'t str)>) {
        self.at.push(at as u32);
        self.starts.push(self.bytes.len() as u32);
        let pairs: Vec<(u32, u32)> = tags
            .map(|(key, value)| (self.strings.id(key), self.strings.id(value)))
            .collect();
        put_varint(&mut self.bytes, pairs.len() as u64);
        for (key, value) in pairs {
            put_varint(&mut self.bytes, u64::from(key));
            put_varint(&mut self.bytes, u64::from(value));
        }
    }

    /// The road nodes (among `ids`) of the tagged nodes a locate pass kept,
    /// in file order, the first of a repeated one kept.
    fn of_road_nodes(ids: &NodeIds, nodes: Vec<NormalizedNode>) -> Self {
        let mut tagged = Self::default();
        for node in nodes {
            if let Some(at) = ids.index_of(node.node_id) {
                tagged.push(at, node.tags.iter());
            }
        }
        tagged.finish();
        tagged
    }

    /// Done pushing: the nodes by position, the first of a repeated one
    /// kept, and the strings by id.
    fn finish(&mut self) {
        let mut order: Vec<u32> = (0..self.at.len() as u32).collect();
        order.sort_by_key(|at| self.at[*at as usize]);
        order.dedup_by_key(|at| self.at[*at as usize]);
        self.at = order.iter().map(|at| self.at[*at as usize]).collect();
        self.starts = order.iter().map(|at| self.starts[*at as usize]).collect();
        self.strings.finish();
    }

    /// The tagged nodes' ids, ascending; their positions are in `ids`.
    pub(crate) fn node_ids(&self, ids: &NodeIds) -> Vec<i64> {
        let mut bucket = 0;
        self.at
            .iter()
            .map(|at| {
                while ids.starts[bucket + 1] <= *at {
                    bucket += 1;
                }
                ((ids.first_bucket + bucket as i64) << 16) | i64::from(ids.low[*at as usize])
            })
            .collect()
    }

    /// The tags of the `index`th tagged node, appended to `out`.
    pub(crate) fn tags<'s>(&'s self, index: usize, out: &mut Vec<(&'s str, &'s str)>) {
        let mut offset = self.starts[index] as usize;
        let count = get_varint(&self.bytes, &mut offset);
        for _ in 0..count {
            let key = get_varint(&self.bytes, &mut offset) as u32;
            let value = get_varint(&self.bytes, &mut offset) as u32;
            out.push((self.strings.get(key), self.strings.get(value)));
        }
    }
}

/// One relation of [`PackedRelations`], decoded.
pub(crate) struct Relation<'a> {
    pub id: i64,
    pub tags: Vec<(&'a str, &'a str)>,
    /// `(type, id, role)`.
    pub members: Vec<(RelationMemberType, i64, &'a str)>,
}

/// Relations packed: id, tags and members (role interned, ids as deltas).
#[derive(Default)]
pub(crate) struct PackedRelations {
    starts: Vec<u64>,
    bytes: Vec<u8>,
    strings: Strings,
}

impl PackedRelations {
    pub(crate) fn push(&mut self, relation: &NormalizedRelation) {
        self.starts.push(self.bytes.len() as u64);
        put_varint(&mut self.bytes, zigzag(relation.relation_id));
        let tags: Vec<(u32, u32)> = relation
            .tags
            .iter()
            .map(|(key, value)| (self.strings.id(key), self.strings.id(value)))
            .collect();
        put_varint(&mut self.bytes, tags.len() as u64);
        for (key, value) in tags {
            put_varint(&mut self.bytes, u64::from(key));
            put_varint(&mut self.bytes, u64::from(value));
        }
        put_varint(&mut self.bytes, relation.members.len() as u64);
        let mut last = 0i64;
        for member in &relation.members {
            let kind = match member.member_type {
                RelationMemberType::Node => 0,
                RelationMemberType::Way => 1,
                RelationMemberType::Relation => 2,
            };
            let role = self.strings.id(&member.role);
            put_varint(&mut self.bytes, kind);
            put_varint(&mut self.bytes, zigzag(member.member_id.wrapping_sub(last)));
            last = member.member_id;
            put_varint(&mut self.bytes, u64::from(role));
        }
    }

    /// Done pushing: sorted by id, repeats dropped.
    pub(crate) fn finish(&mut self) {
        self.strings.finish();
        let mut order: Vec<(i64, u64)> = self
            .starts
            .iter()
            .map(|start| {
                let mut at = *start as usize;
                (unzigzag(get_varint(&self.bytes, &mut at)), *start)
            })
            .collect();
        order.sort_by_key(|(id, _)| *id);
        order.dedup_by_key(|(id, _)| *id);
        self.starts = order.into_iter().map(|(_, start)| start).collect();
        self.bytes.shrink_to_fit();
    }

    pub(crate) fn len(&self) -> usize {
        self.starts.len()
    }

    pub(crate) fn get(&self, index: usize) -> Relation<'_> {
        let mut at = self.starts[index] as usize;
        let id = unzigzag(get_varint(&self.bytes, &mut at));
        let count = get_varint(&self.bytes, &mut at);
        let mut tags = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let key = get_varint(&self.bytes, &mut at) as u32;
            let value = get_varint(&self.bytes, &mut at) as u32;
            tags.push((self.strings.get(key), self.strings.get(value)));
        }
        let count = get_varint(&self.bytes, &mut at);
        let mut members = Vec::with_capacity(count as usize);
        let mut last = 0i64;
        for _ in 0..count {
            let kind = match get_varint(&self.bytes, &mut at) {
                0 => RelationMemberType::Node,
                1 => RelationMemberType::Way,
                _ => RelationMemberType::Relation,
            };
            last = last.wrapping_add(unzigzag(get_varint(&self.bytes, &mut at)));
            let role = get_varint(&self.bytes, &mut at) as u32;
            members.push((kind, last, self.strings.get(role)));
        }
        Relation { id, tags, members }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn way_tags_kept_in_a_temporary_file_read_back_by_block() {
        let dir = std::env::temp_dir();
        let mut ways = PackedWays::with_tags(&dir).expect("a temporary file");
        let tags_of = |way: usize| -> Vec<(String, String)> {
            (0..[0, 1, 3, 130][way % 4])
                .map(|at| (format!("k{at}"), format!("v{way}-{at}é")))
                .collect()
        };
        for way in 0..2500usize {
            let tags = tags_of(way);
            ways.push(
                way as i64 + 1,
                &[1, 2],
                tags.iter()
                    .map(|(key, value)| (key.as_str(), value.as_str())),
            );
        }
        ways.finish().expect("the tags written");
        assert_eq!(ways.block_count(), 3);
        let (mut bytes, mut ends) = (Vec::new(), Vec::new());
        let mut way = 0;
        for block in 0..ways.block_count() {
            ways.block_tags(block, &mut bytes).expect("the tags read");
            let mut tags = Vec::new();
            let mut at = 0;
            read_tags(&bytes, &mut tags, &mut ends);
            let mut start = 0;
            for end in &ends {
                let want = tags_of(way);
                let got: Vec<(String, String)> = tags[start..*end]
                    .iter()
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect();
                assert_eq!(got, want, "way {way}");
                at = tags_end(&bytes, at);
                start = *end;
                way += 1;
            }
            assert_eq!(at, bytes.len());
        }
        assert_eq!(way, 2500);
    }

    #[test]
    fn packed_ways_and_their_node_ids_read_back() {
        let mut ways = PackedWays::new();
        let refs: Vec<Vec<i64>> = (0..3000)
            .map(|way| {
                (0..(way % 7) as i64)
                    .map(|at| 5 + at * 70_001 + way as i64 * 13)
                    .collect()
            })
            .collect();
        for (way, refs) in refs.iter().enumerate() {
            ways.push(10 + way as i64 * 3, refs, std::iter::empty());
        }
        ways.finish().expect("no tags kept");
        let mut seen = 0;
        for block in 0..ways.block_count() {
            ways.each_in_block(block, &mut |index, way| {
                assert_eq!(way.id, 10 + index as i64 * 3);
                assert_eq!(way.refs, refs[index].as_slice());
                seen += 1;
            });
        }
        assert_eq!(seen, 3000);
        let (ids, shared) = road_node_ids(&ways);
        for refs_per_pass in [1, 500, 4000] {
            let passes = node_ids_in_passes(&ways, refs_per_pass);
            assert!((&passes.0.starts, &passes.0.low) == (&ids.starts, &ids.low));
            assert_eq!(passes.1, shared);
        }
        let mut all: Vec<i64> = refs.iter().flatten().copied().collect();
        all.sort_unstable();
        let mut distinct = all.clone();
        distinct.dedup();
        assert_eq!(ids.len(), distinct.len());
        assert_eq!(
            ids.starts.len() as i64,
            (distinct.last().expect("ids") >> 16) - (distinct[0] >> 16) + 3
        );
        assert_eq!(ids.ids(0..ids.len()), distinct);
        for (at, id) in distinct.iter().enumerate().step_by(97) {
            assert_eq!(ids.id_at(at), *id);
        }
        let mut tagged = TaggedNodes::default();
        for at in (0..ids.len()).step_by(31) {
            tagged.push(at, [("at", at.to_string().as_str())].into_iter());
        }
        tagged.finish();
        let tagged_ids: Vec<i64> = distinct.iter().copied().step_by(31).collect();
        assert_eq!(tagged.node_ids(&ids), tagged_ids);
        let mut tags = Vec::new();
        tagged.tags(2, &mut tags);
        assert_eq!(tags, [("at", "62")]);
        for (at, id) in distinct.iter().enumerate() {
            assert_eq!(ids.index_of(*id), Some(at));
            let repeated = all.iter().filter(|other| *other == id).count() > 1;
            assert_eq!(shared[at / 64] >> (at % 64) & 1 != 0, repeated);
        }
        assert_eq!(ids.index_of(4), None);
        let finder = NodeFinder::new(&ids);
        let mut found = Vec::new();
        for step in [1, 7, distinct.len() - 1] {
            let asked: Vec<usize> = (0..distinct.len())
                .map(|at| at * step % distinct.len())
                .collect();
            let wanted: Vec<i64> = asked.iter().map(|at| distinct[*at]).collect();
            finder.indices_of(&wanted, &mut found);
            assert!(found.iter().map(|at| *at as usize).eq(asked));
        }

        // The cursor answers as the lookup does for ascending ids, present
        // or not, across buckets.
        let mut cursor = ids.cursor();
        let mut sought = 0;
        for id in (0..distinct.last().unwrap() + 3).step_by(7) {
            assert_eq!(cursor.seek(id), ids.index_of(id), "id {id}");
            sought += 1;
        }
        assert!(sought > 1000);
        for (at, id) in distinct.iter().enumerate().step_by(97) {
            assert_eq!(ids.id_at(at), *id);
        }
    }

    /// The streamed read of the nodes finds the locations `locate_nodes`
    /// finds and the tagged road nodes a read of its own finds, and refs
    /// filled from it in several passes match one in-memory pass.
    #[test]
    fn streamed_node_locations_match_a_locate_nodes_read() {
        let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let dir = tempfile::tempdir().unwrap();
        let mut ways = PackedWays::new();
        read_road_ways(&input, 2, &mut ways, None, &|| false).unwrap();
        let (ids, _) = road_node_ids(&ways);
        assert!(ids.len() > 1000, "{}", ids.len());

        let (nodes, tagged) = stream_node_locations(
            &input,
            &ids,
            2,
            dir.path(),
            Some(crate::KEPT_NODES),
            &|| false,
        )
        .unwrap();
        let mut located = locate_nodes(
            &input,
            IngestBuildProfile::DesktopFull,
            ids.ids(0..ids.len()),
            LocateOptions::new()
                .worker_threads(2)
                .keep_nodes(crate::KEPT_NODES),
            |_| {},
            || false,
        )
        .unwrap();
        let mut found = 0;
        for (at, id) in ids.ids(0..ids.len()).into_iter().enumerate() {
            assert_eq!(
                nodes.get(at),
                located.locations.get_decimicro(id),
                "node {id}"
            );
            found += usize::from(nodes.get(at).is_some());
        }
        assert_eq!(found, located.locations.located_count());

        // The tagged road nodes, as the locate read keeps them.
        let alone = TaggedNodes::of_road_nodes(&ids, std::mem::take(&mut located.tagged_nodes));
        let same_tags = |a: &TaggedNodes, b: &TaggedNodes| {
            assert_eq!(a.at, b.at);
            for index in 0..a.at.len() {
                let (mut got, mut want) = (Vec::new(), Vec::new());
                a.tags(index, &mut got);
                b.tags(index, &mut want);
                assert_eq!(got, want, "node {}", a.at[index]);
                assert!(!got.is_empty());
            }
            a.at.len()
        };
        let kept = same_tags(&tagged, &alone);
        assert!(kept > 10, "{kept}");

        // One locate read, or the streamed read and several passes.
        let refs_of = |nodes_per_pass, keep| {
            let (coords, tagged) = locate_way_refs(
                &input,
                &ids,
                &ways,
                2,
                dir.path(),
                Some(nodes_per_pass),
                keep,
                &|| false,
            )
            .unwrap();
            ((coords.slots.map.to_vec(), coords.missing), tagged)
        };
        let (once, no_tags) = refs_of(usize::MAX, None);
        assert!(no_tags.is_none());
        assert!(once.0.chunks(8).any(|slot| slot_location(slot).is_some()));
        let (passes, no_tags) = refs_of(500, None);
        assert!(passes == once && no_tags.is_none());
        for nodes_per_pass in [usize::MAX, 500] {
            let (refs, tags) = refs_of(nodes_per_pass, Some(crate::KEPT_NODES));
            assert!(refs == once);
            assert_eq!(same_tags(&tags.unwrap(), &alone), kept);
        }
        // Nothing left behind.
        drop(nodes);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
