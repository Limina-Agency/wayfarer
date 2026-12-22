//! A partition's road extract kept for the split of the same extract
//! (`wayfarer partition --keep-roads DIR`, then `wayfarer split --roads DIR`
//! or `wayfarer compile-bundle --roads DIR`): the ways with their tags, the
//! restriction, route and lane connectivity relations, the road node ids, the refs' locations
//! and the tagged road nodes, so that the split neither reads the ways
//! again nor reads the extract's nodes at all (two thirds of both stages'
//! time on a continent).
//!
//! The directory holds one file per part and `roads.json`, written last,
//! which names the extract (its blake3 hash, as the container map does, and
//! its length): a directory without it is incomplete. The files are this
//! crate's own, little-endian, and are read only by the same version.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    NodeIds, PackedRelations, PackedWays, Spill, Strings, TaggedNodes, WayCoords, WayTags,
};

/// Version 3 also retains lane connectivity relations. Older caches can omit them.
const VERSION: u32 = 3;
/// Starts every binary file.
const MAGIC: &[u8; 8] = b"WFROADS1";

const HEADER: &str = "roads.json";
const WAYS: &str = "ways.bin";
const WAY_TAGS: &str = "way-tags.bin";
const NODE_IDS: &str = "node-ids.bin";
const RELATIONS: &str = "relations.bin";
const REFS: &str = "refs.bin";
const TAGGED_NODES: &str = "tagged-nodes.bin";

/// `roads.json`: which extract the files are of.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    version: u32,
    /// The extract's blake3 hash ([`wayfarer_package::container_map::ContainerMap::dataset_hash`])
    /// and length in bytes.
    dataset_hash: String,
    input_bytes: u64,
    way_count: usize,
    ref_count: u64,
    node_count: usize,
}

/// Where a partition keeps its road extract, part by part as it goes.
pub(crate) struct KeepRoads {
    dir: PathBuf,
}

impl KeepRoads {
    /// Keeps the road extract in `dir` (created), removing the header a
    /// previous one left first, so that a partition that fails leaves no
    /// directory the split would read.
    pub(crate) fn start(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let header = dir.join(HEADER);
        match std::fs::remove_file(&header) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", header.display())),
        }
        Ok(Self {
            dir: dir.to_path_buf(),
        })
    }

    /// Where the ways' tags and the refs' locations are written while the
    /// partition runs (then kept under their own names).
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn save_relations(&self, relations: &PackedRelations) -> Result<(), String> {
        let mut out = Out::create(&self.dir.join(RELATIONS))?;
        out.u64s(&relations.starts)?;
        out.bytes(&relations.bytes)?;
        out.strings(&relations.strings)?;
        out.finish()
    }

    pub(crate) fn save_node_ids(&self, ids: &NodeIds, shared: &[u64]) -> Result<(), String> {
        let mut out = Out::create(&self.dir.join(NODE_IDS))?;
        out.u64(ids.first_bucket as u64)?;
        out.u32s(&ids.starts)?;
        out.u16s(&ids.low)?;
        out.u64s(shared)?;
        out.finish()
    }

    pub(crate) fn save_tagged_nodes(&self, tagged: &TaggedNodes) -> Result<(), String> {
        let mut out = Out::create(&self.dir.join(TAGGED_NODES))?;
        out.u32s(&tagged.at)?;
        out.u32s(&tagged.starts)?;
        out.bytes(&tagged.bytes)?;
        out.strings(&tagged.strings)?;
        out.finish()
    }

    /// Keeps the ways (with their tags) and the refs' locations, then
    /// writes the header naming `input`, whose hash is `dataset_hash`.
    pub(crate) fn finish(
        self,
        ways: PackedWays,
        coords: WayCoords,
        node_count: usize,
        input: &Path,
        dataset_hash: &str,
    ) -> Result<(), String> {
        let PackedWays {
            bytes,
            block_starts,
            ref_starts,
            count,
            last_id,
            previous_id,
            ascending,
            repeated,
            ref_count,
            min_ref,
            max_ref,
            tags,
        } = ways;
        let Some(tags) = tags else {
            return Err("the ways' tags were not kept".into());
        };
        if let Some(error) = tags.error {
            return Err(error);
        }
        let (tag_starts, tag_len) = tags.spill.keep_as(&self.dir.join(WAY_TAGS))?;
        let mut out = Out::create(&self.dir.join(WAYS))?;
        out.u64(count as u64)?;
        out.u64(last_id as u64)?;
        out.u64(u64::from(previous_id.is_some()))?;
        out.u64(previous_id.unwrap_or(0) as u64)?;
        out.u64(u64::from(ascending))?;
        out.u64(repeated as u64)?;
        out.u64(ref_count)?;
        out.u64(min_ref as u64)?;
        out.u64(max_ref as u64)?;
        out.bytes(&bytes)?;
        drop(bytes);
        out.u64s(&block_starts)?;
        out.u64s(&ref_starts)?;
        out.u64s(&tag_starts)?;
        out.u64(tag_len)?;
        out.finish()?;
        coords.keep_as(&self.dir.join(REFS))?;
        let header = Header {
            version: VERSION,
            dataset_hash: dataset_hash.to_string(),
            input_bytes: input_len(input)?,
            way_count: count,
            ref_count,
            node_count,
        };
        let text = serde_json::to_string_pretty(&header).map_err(|error| error.to_string())?;
        let path = self.dir.join(HEADER);
        std::fs::write(&path, text + "\n").map_err(|error| format!("{}: {error}", path.display()))
    }
}

/// What [`KeepRoads`] kept, read back.
pub(crate) struct KeptRoads {
    pub ways: PackedWays,
    pub ids: NodeIds,
    pub shared: Vec<u64>,
    pub relations: PackedRelations,
    pub coords: WayCoords,
    pub tagged: TaggedNodes,
}

/// The road extract a partition of `input` kept in `dir`, checked against
/// the container map's `dataset_hash` and `input`'s length. The files stay.
pub(crate) fn open_kept_roads(
    dir: &Path,
    input: &Path,
    dataset_hash: &str,
) -> Result<KeptRoads, String> {
    let path = dir.join(HEADER);
    let text = std::fs::read_to_string(&path).map_err(|error| {
        format!(
            "{}: {error} (no road extract kept by a complete `wayfarer partition --keep-roads`)",
            path.display()
        )
    })?;
    let header: Header =
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    if header.version != VERSION {
        return Err(format!(
            "{}: kept by another version of wayfarer (layout {}, not {VERSION})",
            path.display(),
            header.version
        ));
    }
    if header.dataset_hash != dataset_hash {
        return Err(format!(
            "{}: kept from another extract than the container map's (hash {}, not {dataset_hash})",
            path.display(),
            header.dataset_hash
        ));
    }
    let input_bytes = input_len(input)?;
    if header.input_bytes != input_bytes {
        return Err(format!(
            "{}: kept from an extract of {} bytes, not {} ({input_bytes})",
            path.display(),
            header.input_bytes,
            input.display()
        ));
    }

    let mut read = In::open(&dir.join(WAYS))?;
    let count = read.u64()? as usize;
    let last_id = read.u64()? as i64;
    let has_previous = read.u64()? != 0;
    let previous = read.u64()? as i64;
    let ascending = read.u64()? != 0;
    let repeated = read.u64()? as usize;
    let ref_count = read.u64()?;
    let min_ref = read.u64()? as i64;
    let max_ref = read.u64()? as i64;
    let bytes = read.bytes()?;
    let block_starts = read.u64s()?;
    let ref_starts = read.u64s()?;
    let tag_starts = read.u64s()?;
    let tag_len = read.u64()?;
    read.end()?;
    if count != header.way_count
        || ref_count != header.ref_count
        || block_starts.len() != ref_starts.len()
        || block_starts.len() != tag_starts.len()
        || block_starts.len() != count.div_ceil(super::WAYS_PER_BLOCK)
    {
        return Err(format!("{}: inconsistent", dir.join(WAYS).display()));
    }
    let ways = PackedWays {
        bytes,
        block_starts,
        ref_starts,
        count,
        last_id,
        previous_id: has_previous.then_some(previous),
        ascending,
        repeated,
        ref_count,
        min_ref,
        max_ref,
        tags: Some(WayTags {
            spill: Spill::open(&dir.join(WAY_TAGS), tag_starts, tag_len)?,
            block: Vec::new(),
            error: None,
        }),
    };

    let mut read = In::open(&dir.join(NODE_IDS))?;
    let first_bucket = read.u64()? as i64;
    let starts = read.u32s()?;
    let low = read.u16s()?;
    let shared = read.u64s()?;
    read.end()?;
    if low.len() != header.node_count
        || shared.len() != low.len().div_ceil(64)
        || starts
            .last()
            .is_some_and(|last| *last as usize != low.len())
    {
        return Err(format!("{}: inconsistent", dir.join(NODE_IDS).display()));
    }
    let ids = NodeIds {
        first_bucket,
        starts,
        low,
    };

    let mut read = In::open(&dir.join(RELATIONS))?;
    let starts = read.u64s()?;
    let bytes = read.bytes()?;
    let strings = read.strings()?;
    read.end()?;
    let relations = PackedRelations {
        starts,
        bytes,
        strings,
    };

    let mut read = In::open(&dir.join(TAGGED_NODES))?;
    let at = read.u32s()?;
    let starts = read.u32s()?;
    let bytes = read.bytes()?;
    let strings = read.strings()?;
    read.end()?;
    if at.len() != starts.len()
        || !at.is_sorted_by(|a, b| a < b)
        || at
            .last()
            .is_some_and(|last| *last as usize >= header.node_count)
        || starts
            .last()
            .is_some_and(|last| *last as usize >= bytes.len())
    {
        return Err(format!(
            "{}: inconsistent",
            dir.join(TAGGED_NODES).display()
        ));
    }
    let tagged = TaggedNodes {
        at,
        starts,
        bytes,
        strings,
    };

    let coords = WayCoords::open(&dir.join(REFS), &ways)?;
    Ok(KeptRoads {
        ways,
        ids,
        shared,
        relations,
        coords,
        tagged,
    })
}

fn input_len(input: &Path) -> Result<u64, String> {
    std::fs::metadata(input)
        .map(|metadata| metadata.len())
        .map_err(|error| format!("{}: {error}", input.display()))
}

/// Elements of an array converted per chunk of this many bytes.
const CHUNK_BYTES: usize = 1 << 20;

/// A binary file written: [`MAGIC`], then numbers and arrays, each array
/// its length first.
struct Out {
    file: BufWriter<File>,
    path: PathBuf,
}

impl Out {
    fn create(path: &Path) -> Result<Self, String> {
        let file = File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut out = Self {
            file: BufWriter::with_capacity(CHUNK_BYTES, file),
            path: path.to_path_buf(),
        };
        out.raw(MAGIC)?;
        Ok(out)
    }

    fn raw(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.file
            .write_all(bytes)
            .map_err(|error| format!("{}: {error}", self.path.display()))
    }

    fn u64(&mut self, value: u64) -> Result<(), String> {
        self.raw(&value.to_le_bytes())
    }

    fn bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.u64(bytes.len() as u64)?;
        self.raw(bytes)
    }

    fn array<T: Copy, const N: usize>(
        &mut self,
        values: &[T],
        to_bytes: fn(T) -> [u8; N],
    ) -> Result<(), String> {
        self.u64(values.len() as u64)?;
        let mut buffer = Vec::with_capacity(CHUNK_BYTES);
        for chunk in values.chunks(CHUNK_BYTES / N) {
            buffer.clear();
            for value in chunk {
                buffer.extend_from_slice(&to_bytes(*value));
            }
            self.raw(&buffer)?;
        }
        Ok(())
    }

    fn u64s(&mut self, values: &[u64]) -> Result<(), String> {
        self.array(values, u64::to_le_bytes)
    }

    fn u32s(&mut self, values: &[u32]) -> Result<(), String> {
        self.array(values, u32::to_le_bytes)
    }

    fn u16s(&mut self, values: &[u16]) -> Result<(), String> {
        self.array(values, u16::to_le_bytes)
    }

    /// Interned strings, by id.
    fn strings(&mut self, strings: &Strings) -> Result<(), String> {
        self.u64(strings.by_id.len() as u64)?;
        for text in &strings.by_id {
            self.bytes(text.as_bytes())?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), String> {
        self.file
            .flush()
            .map_err(|error| format!("{}: {error}", self.path.display()))
    }
}

/// A binary file [`Out`] wrote, read back in the same order.
struct In {
    file: BufReader<File>,
    path: PathBuf,
    /// Bytes not read yet, so that a length past the end is refused before
    /// anything is allocated for it.
    left: u64,
}

impl In {
    fn open(path: &Path) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("{}: {error}", path.display());
        let file = File::open(path).map_err(failed)?;
        let left = file.metadata().map_err(failed)?.len();
        let mut read = Self {
            file: BufReader::with_capacity(CHUNK_BYTES, file),
            path: path.to_path_buf(),
            left,
        };
        let mut magic = [0u8; 8];
        read.raw(&mut magic)?;
        if &magic != MAGIC {
            return Err(format!("{}: not a kept road extract", path.display()));
        }
        Ok(read)
    }

    fn truncated(&self) -> String {
        format!("{}: truncated", self.path.display())
    }

    fn raw(&mut self, out: &mut [u8]) -> Result<(), String> {
        if (out.len() as u64) > self.left {
            return Err(self.truncated());
        }
        self.file
            .read_exact(out)
            .map_err(|error| format!("{}: {error}", self.path.display()))?;
        self.left -= out.len() as u64;
        Ok(())
    }

    fn u64(&mut self) -> Result<u64, String> {
        let mut bytes = [0u8; 8];
        self.raw(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// An array's length, refused when its elements of `size` bytes would
    /// run past the end.
    fn len(&mut self, size: u64) -> Result<usize, String> {
        let len = self.u64()?;
        if len.checked_mul(size).is_none_or(|bytes| bytes > self.left) {
            return Err(self.truncated());
        }
        Ok(len as usize)
    }

    fn bytes(&mut self) -> Result<Vec<u8>, String> {
        let len = self.len(1)?;
        let mut out = vec![0u8; len];
        self.raw(&mut out)?;
        Ok(out)
    }

    fn array<T, const N: usize>(&mut self, from_bytes: fn([u8; N]) -> T) -> Result<Vec<T>, String> {
        let len = self.len(N as u64)?;
        let mut out = Vec::with_capacity(len);
        let mut buffer = vec![0u8; CHUNK_BYTES / N * N];
        while out.len() < len {
            let take = (len - out.len()).min(CHUNK_BYTES / N);
            let chunk = &mut buffer[..take * N];
            self.raw(chunk)?;
            out.extend(
                chunk
                    .as_chunks::<N>()
                    .0
                    .iter()
                    .map(|bytes| from_bytes(*bytes)),
            );
        }
        Ok(out)
    }

    fn u64s(&mut self) -> Result<Vec<u64>, String> {
        self.array(u64::from_le_bytes)
    }

    fn u32s(&mut self) -> Result<Vec<u32>, String> {
        self.array(u32::from_le_bytes)
    }

    fn u16s(&mut self) -> Result<Vec<u16>, String> {
        self.array(u16::from_le_bytes)
    }

    /// Interned strings, by id ([`Out::strings`]).
    fn strings(&mut self) -> Result<Strings, String> {
        let count = self.len(8)?;
        let mut by_id = Vec::with_capacity(count);
        for _ in 0..count {
            let text = String::from_utf8(self.bytes()?)
                .map_err(|_| format!("{}: inconsistent", self.path.display()))?;
            by_id.push(text.into_boxed_str());
        }
        Ok(Strings {
            ids: Default::default(),
            by_id,
        })
    }

    /// Nothing is left to read.
    fn end(self) -> Result<(), String> {
        if self.left == 0 {
            Ok(())
        } else {
            Err(format!("{}: longer than written", self.path.display()))
        }
    }
}
