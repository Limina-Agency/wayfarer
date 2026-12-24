//! Files of data derived from a bundle, kept beside its manifest: they name
//! what they were made from by a key and end in a checksum, and a reader
//! that finds another key, a bad checksum or no file does without. The
//! packages and the manifest don't refer to them.
//!
//! Layout: a magic number (8 bytes), the key (32 bytes), the body, then the
//! BLAKE3 hash of everything before it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const HEADER_BYTES: usize = 8 + 32;
const HASH_BYTES: usize = 32;

/// `<manifest's stem>.<name>.bin` beside the manifest.
pub(crate) fn path(manifest: &Path, name: &str) -> PathBuf {
    let mut file = manifest
        .file_stem()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    file.push(format!(".{name}.bin"));
    manifest.with_file_name(file)
}

/// Adds a bundle's containers to a key: in order, each by its region id, its
/// package's content hash (which covers its portals and bounds) and a count.
pub(crate) fn key_containers<'a>(
    hasher: &mut blake3::Hasher,
    containers: impl IntoIterator<Item = (&'a [u8; 16], &'a str, usize)>,
) {
    for (region_id, content_hash, count) in containers {
        hasher.update(region_id);
        hasher.update(&(content_hash.len() as u64).to_le_bytes());
        hasher.update(content_hash.as_bytes());
        hasher.update(&(count as u64).to_le_bytes());
    }
}

/// Writes the file at `path`, replacing one there only once complete.
pub(crate) fn write(
    path: &Path,
    magic: &[u8; 8],
    key: &[u8; 32],
    body: &[u8],
) -> std::io::Result<()> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(magic).update(key).update(body);
    let (temp, mut file) = crate::temp_file::create_beside(path, "tmp")?;
    let written = [&magic[..], key, body, hasher.finalize().as_bytes()]
        .into_iter()
        .try_for_each(|part| file.write_all(part))
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            drop(file);
            std::fs::rename(&temp, path)
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// The body of the file at `path`; `None` when there is no readable file,
/// or it is damaged, of another kind or has another key.
pub(crate) fn read(path: &Path, magic: &[u8; 8], key: &[u8; 32]) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; HEADER_BYTES];
    file.read_exact(&mut header).ok()?;
    if header[..8] != *magic || header[8..] != *key {
        return None;
    }
    let mut body = Vec::new();
    file.read_to_end(&mut body).ok()?;
    let hash = body.split_off(body.len().checked_sub(HASH_BYTES)?);
    let mut hasher = blake3::Hasher::new();
    hasher.update(&header).update(&body);
    (hasher.finalize().as_bytes()[..] == *hash).then_some(body)
}

#[cfg(test)]
/// `read` accepts the file at `path` as it is, and not with any byte
/// changed, cut short or longer.
pub(crate) fn assert_only_whole(path: &Path, read: impl Fn() -> bool) {
    let bytes = std::fs::read(path).unwrap();
    assert!(read());
    for at in 0..bytes.len() {
        let mut changed = bytes.clone();
        changed[at] ^= 1;
        std::fs::write(path, &changed).unwrap();
        assert!(!read(), "byte {at}");
    }
    for len in [0, 8, HEADER_BYTES, HEADER_BYTES + 16, bytes.len() - 1] {
        std::fs::write(path, &bytes[..len]).unwrap();
        assert!(!read(), "{len} bytes");
    }
    std::fs::write(path, [&bytes[..], &[0]].concat()).unwrap();
    assert!(!read(), "a byte more");
    std::fs::write(path, &bytes).unwrap();
    assert!(read());
}
