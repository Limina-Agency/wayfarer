//! An extract's road ways and road nodes held compactly, for the passes that
//! read a whole continent's roads at once ([`crate::partition_pbf`],
//! [`crate::split`]): the ways' node refs (and tags, interned) packed as
//! varints, each road node's id in two bytes under a directory of 65,536-id
//! buckets, and its location in a memory-mapped temporary file that the
//! system pages out while other passes need the memory.

// The split reads ways with their ids and tags too; until it does, the
// partition alone uses this module.
#![allow(dead_code)]

use std::fs::File;
use std::path::{Path, PathBuf};

use osm_pbf_ingest::{
    IngestBuildProfile, LocateOptions, NodeBatch, NormalizedRelation, Pass2Options, Pass2Sink,
    RelationBatch, RelationMemberType, TagsRef, WayBatch, locate_nodes, run_pass2_with_options,
};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

/// Road nodes located per pass when the memory available is unknown.
pub(crate) const DEFAULT_NODES_PER_PASS: usize = 128 << 20;

/// Ways per block of [`PackedWays`], the unit of parallel decoding.
const WAYS_PER_BLOCK: usize = 1024;
/// Refs sorted at once while [`NodeIds`] is built, at most about.
const REFS_PER_PASS: u64 = 64 << 20;

fn put_varint(bytes: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn get_varint(bytes: &[u8], at: &mut usize) -> u64 {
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

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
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
    /// `(key, value)` string ids; empty unless tags are kept.
    pub tags: &'a [(u32, u32)],
}

/// Ways packed: per way its id (a delta within its block), its node refs
/// (zigzag deltas) and, when kept, its tags.
pub(crate) struct PackedWays {
    bytes: Vec<u8>,
    block_starts: Vec<u64>,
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
    keep_tags: bool,
    pub strings: Strings,
}

impl PackedWays {
    pub(crate) fn new(keep_tags: bool) -> Self {
        Self {
            bytes: Vec::new(),
            block_starts: Vec::new(),
            count: 0,
            last_id: 0,
            previous_id: None,
            ascending: true,
            repeated: 0,
            ref_count: 0,
            min_ref: i64::MAX,
            max_ref: i64::MIN,
            keep_tags,
            strings: Strings::default(),
        }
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
            self.block_starts.push(self.bytes.len() as u64);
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
        if self.keep_tags {
            let pairs: Vec<(u32, u32)> = tags
                .map(|(key, value)| (self.strings.id(key), self.strings.id(value)))
                .collect();
            put_varint(&mut self.bytes, pairs.len() as u64);
            for (key, value) in pairs {
                put_varint(&mut self.bytes, u64::from(key));
                put_varint(&mut self.bytes, u64::from(value));
            }
        }
    }

    /// Done pushing: the strings by id.
    pub(crate) fn finish(&mut self) {
        self.strings.finish();
        self.bytes.shrink_to_fit();
    }

    pub(crate) fn len(&self) -> usize {
        self.count
    }

    pub(crate) fn block_count(&self) -> usize {
        self.block_starts.len()
    }

    /// The ways of block `block` in order, with their indices.
    pub(crate) fn each_in_block(&self, block: usize, each: &mut dyn FnMut(usize, Way<'_>)) {
        let mut at = self.block_starts[block] as usize;
        let first = block * WAYS_PER_BLOCK;
        let end = (first + WAYS_PER_BLOCK).min(self.count);
        let (mut refs, mut tags) = (Vec::new(), Vec::new());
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
            tags.clear();
            if self.keep_tags {
                let count = get_varint(&self.bytes, &mut at);
                for _ in 0..count {
                    let key = get_varint(&self.bytes, &mut at) as u32;
                    let value = get_varint(&self.bytes, &mut at) as u32;
                    tags.push((key, value));
                }
            }
            each(
                index,
                Way {
                    id,
                    refs: &refs,
                    tags: &tags,
                },
            );
        }
    }

    /// The ways at `indices` (ascending), in order.
    pub(crate) fn each_at(&self, indices: &[u32], each: &mut dyn FnMut(usize, Way<'_>)) {
        let mut at = 0;
        while at < indices.len() {
            let block = indices[at] as usize / WAYS_PER_BLOCK;
            let end = at
                + indices[at..]
                    .partition_point(|index| (*index as usize) < (block + 1) * WAYS_PER_BLOCK);
            let wanted = &indices[at..end];
            let mut next = 0;
            self.each_in_block(block, &mut |index, way| {
                if next < wanted.len() && wanted[next] as usize == index {
                    next += 1;
                    each(index, way);
                }
            });
            at = end;
        }
    }
}

/// Folds every way of `ways` in parallel, one fold per block, the folds
/// merged in block order.
pub(crate) fn fold_ways<T: Send>(
    ways: &PackedWays,
    init: impl Fn() -> T + Sync + Send,
    each: impl Fn(&mut T, &Way<'_>) + Sync + Send,
    merge: impl Fn(T, T) -> T + Sync + Send,
) -> T {
    (0..ways.block_count())
        .into_par_iter()
        .fold(&init, |mut acc, block| {
            ways.each_in_block(block, &mut |_, way| each(&mut acc, &way));
            acc
        })
        .reduce(&init, &merge)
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
    ways.finish();
    Ok(())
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

/// The distinct node ids of `ways`, and per position whether the ways refer
/// to it more than once. Sorts at most about [`REFS_PER_PASS`] refs at once,
/// one range of ids per pass.
pub(crate) fn road_node_ids(ways: &PackedWays) -> (NodeIds, Vec<u64>) {
    let mut ids = NodeIds {
        first_bucket: 0,
        starts: vec![0],
        low: Vec::new(),
    };
    let mut shared: Vec<u64> = Vec::new();
    if ways.ref_count == 0 {
        return (ids, shared);
    }
    let (first_bucket, last_bucket) = (ways.min_ref >> 16, ways.max_ref >> 16);
    ids.first_bucket = first_bucket;
    let buckets = (last_bucket - first_bucket + 1) as u64;
    let passes = ways.ref_count.div_ceil(REFS_PER_PASS).clamp(1, buckets);
    let mut filled_buckets = 0u64;
    for pass in 0..passes {
        let (from, to) = (buckets * pass / passes, buckets * (pass + 1) / passes);
        let (low_id, high_id) = (
            (first_bucket + from as i64) << 16,
            (first_bucket + to as i64) << 16,
        );
        let mut refs: Vec<i64> = (0..ways.block_count())
            .into_par_iter()
            .fold(Vec::new, |mut found, block| {
                ways.each_in_block(block, &mut |_, way| {
                    found.extend(way.refs.iter().filter(|id| (low_id..high_id).contains(*id)));
                });
                found
            })
            .reduce(Vec::new, |mut a, mut b| {
                a.append(&mut b);
                a
            });
        refs.par_sort_unstable();
        for run in refs.chunk_by(|a, b| a == b) {
            let id = run[0];
            let bucket = ((id >> 16) - first_bucket) as u64;
            while filled_buckets < bucket {
                ids.starts.push(ids.low.len() as u32);
                filled_buckets += 1;
            }
            let at = ids.low.len();
            if at.is_multiple_of(64) {
                shared.push(0);
            }
            if run.len() > 1 {
                shared[at / 64] |= 1 << (at % 64);
            }
            ids.low.push(id as u16);
        }
    }
    while filled_buckets < buckets {
        ids.starts.push(ids.low.len() as u32);
        filled_buckets += 1;
    }
    ids.starts.push(ids.low.len() as u32);
    ids.starts.shrink_to_fit();
    ids.low.shrink_to_fit();
    (ids, shared)
}

/// Road node locations by position in [`NodeIds`], in a memory-mapped
/// temporary file (removed when dropped).
pub(crate) struct NodeCoords {
    map: memmap2::MmapMut,
    path: PathBuf,
    _file: File,
}

const MISSING_BYTES: [u8; 8] = {
    let missing = i32::MIN.to_le_bytes();
    [
        missing[0], missing[1], missing[2], missing[3], missing[0], missing[1], missing[2],
        missing[3],
    ]
};

impl NodeCoords {
    pub(crate) fn new(len: usize, dir: &Path) -> Result<Self, String> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let path = dir.join(format!(
            "wayfarer-nodes-{}-{unique}.tmp",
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
        let mut map = unsafe { memmap2::MmapMut::map_mut(&file) }.map_err(failed)?;
        map.par_chunks_mut(8)
            .for_each(|slot| slot.copy_from_slice(&MISSING_BYTES));
        Ok(Self {
            map,
            path,
            _file: file,
        })
    }

    /// The location of the node at `index` in 1e-7 degrees, `None` when the
    /// extract holds none.
    pub(crate) fn get(&self, index: usize) -> Option<(i32, i32)> {
        let slot = &self.map[index * 8..index * 8 + 8];
        if slot == MISSING_BYTES {
            return None;
        }
        let lat = i32::from_le_bytes(slot[0..4].try_into().expect("four bytes"));
        let lng = i32::from_le_bytes(slot[4..8].try_into().expect("four bytes"));
        Some((lat, lng))
    }

    fn set(slot: &mut [u8], lat: i32, lng: i32) {
        slot[0..4].copy_from_slice(&lat.to_le_bytes());
        slot[4..8].copy_from_slice(&lng.to_le_bytes());
    }
}

impl Drop for NodeCoords {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Bytes a road node takes while a pass locates it, about (its id, its
/// location and the lookup's share), with a margin.
const LOCATE_BYTES_PER_NODE: u64 = 20;
/// Road nodes a pass sized by the memory available locates at least.
const MIN_NODES_PER_PASS: usize = 16 << 20;

/// The road nodes a pass can locate in the memory the system has
/// available (Linux `MemAvailable`, which counts the page cache the system
/// can reclaim, such as the locations file's): six tenths of it.
fn nodes_per_pass_available() -> Option<usize> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib: u64 = text
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()?;
    let nodes = kib * 1024 / 10 * 6 / LOCATE_BYTES_PER_NODE;
    Some((nodes as usize).max(MIN_NODES_PER_PASS))
}

/// Locates the road nodes `ids` in `input` into a temporary file in `dir`,
/// and the tagged nodes `keep_nodes` accepts among them. Each pass reads
/// the extract's node blocks and locates at most `nodes_per_pass` nodes, or
/// when that is `None`, as many as the memory available then holds.
pub(crate) fn locate_road_nodes(
    input: &Path,
    ids: &NodeIds,
    threads: usize,
    dir: &Path,
    nodes_per_pass: Option<usize>,
    keep_nodes: Option<fn(&TagsRef<'_>) -> bool>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(NodeCoords, TaggedNodes), String> {
    let mut coords = NodeCoords::new(ids.len(), dir)?;
    let mut tagged = TaggedNodes::default();
    let mut start = 0;
    while start < ids.len() {
        let per_pass = nodes_per_pass
            .or_else(nodes_per_pass_available)
            .unwrap_or(DEFAULT_NODES_PER_PASS)
            .max(1);
        let end = (start + per_pass).min(ids.len());
        let mut options = LocateOptions::new().worker_threads(threads);
        if let Some(keep_nodes) = keep_nodes {
            options = options.keep_nodes(keep_nodes);
        }
        let located = locate_nodes(
            input,
            IngestBuildProfile::DesktopFull,
            ids.ids(start..end),
            options,
            |_| {},
            cancelled,
        )?;
        let locations = &located.locations;
        coords.map[start * 8..end * 8]
            .par_chunks_mut(8)
            .zip(locations.node_ids().par_iter())
            .for_each(|(slot, id)| {
                if let Some((lat, lng)) = locations.get_decimicro(*id) {
                    NodeCoords::set(slot, lat, lng);
                }
            });
        let mut found: Vec<(usize, osm_pbf_ingest::Tags)> = located
            .tagged_nodes
            .into_iter()
            .filter_map(|node| ids.index_of(node.node_id).map(|at| (at, node.tags)))
            .collect();
        found.sort_by_key(|(at, _)| *at);
        found.dedup_by_key(|(at, _)| *at);
        for (at, tags) in found {
            tagged.push(at, tags.iter());
        }
        start = end;
    }
    tagged.strings.finish();
    Ok((coords, tagged))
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

    pub(crate) fn len(&self) -> usize {
        self.at.len()
    }

    /// The tags of the node at `at`, into `out` (cleared); false when it
    /// has none kept.
    pub(crate) fn tags<'s>(&'s self, at: usize, out: &mut Vec<(&'s str, &'s str)>) -> bool {
        out.clear();
        let Ok(found) = self.at.binary_search(&(at as u32)) else {
            return false;
        };
        let mut offset = self.starts[found] as usize;
        let count = get_varint(&self.bytes, &mut offset);
        for _ in 0..count {
            let key = get_varint(&self.bytes, &mut offset) as u32;
            let value = get_varint(&self.bytes, &mut offset) as u32;
            out.push((self.strings.get(key), self.strings.get(value)));
        }
        true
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
    fn packed_ways_and_their_node_ids_read_back() {
        let mut ways = PackedWays::new(false);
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
        ways.finish();
        let mut seen = 0;
        for block in 0..ways.block_count() {
            ways.each_in_block(block, &mut |index, way| {
                assert_eq!(way.id, 10 + index as i64 * 3);
                assert_eq!(way.refs, refs[index].as_slice());
                seen += 1;
            });
        }
        assert_eq!(seen, 3000);
        let mut picked = Vec::new();
        ways.each_at(&[3, 1500, 1501, 2999], &mut |index, _| picked.push(index));
        assert_eq!(picked, vec![3, 1500, 1501, 2999]);
        let (ids, shared) = road_node_ids(&ways);
        let mut all: Vec<i64> = refs.iter().flatten().copied().collect();
        all.sort_unstable();
        let mut distinct = all.clone();
        distinct.dedup();
        assert_eq!(ids.len(), distinct.len());
        assert_eq!(ids.ids(0..ids.len()), distinct);
        for (at, id) in distinct.iter().enumerate() {
            assert_eq!(ids.index_of(*id), Some(at));
            let repeated = all.iter().filter(|other| *other == id).count() > 1;
            assert_eq!(shared[at / 64] >> (at % 64) & 1 != 0, repeated);
        }
        assert_eq!(ids.index_of(4), None);
    }
}
