//! A bundle's overlay landmarks on disk: for one cost column, the overlay
//! distances from and to each landmark state (`docs/design/format-3.md`,
//! section 6), so that a bundle's first route reads them instead of
//! measuring them over the whole bundle.
//!
//! The file sits beside the manifest ([`path`]) and is derived data: it
//! names what it was measured on by a key ([`key`]) and ends in a checksum,
//! and a reader that finds another key, a bad checksum or no file measures
//! the landmarks itself. The packages and the manifest don't refer to it.
//!
//! Layout, little endian: [`MAGIC`], the key (32 bytes), the landmark count
//! (u64), the state count (u64), then per landmark the distances from it by
//! state (f64), then per landmark those to it, then the BLAKE3 hash of
//! everything before it.

use std::path::{Path, PathBuf};

use crate::keyed_file;

/// The file's first bytes; the last four are the layout's version.
pub const MAGIC: [u8; 8] = *b"WFLM\x01\0\0\0";

/// The body's counts.
const COUNT_BYTES: usize = 8 + 8;

/// Overlay distances from and to a set of landmark states.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredLandmarks {
    /// Landmarks.
    pub count: usize,
    /// By landmark, one per state: from the landmark to the state.
    pub from: Box<[f64]>,
    /// By landmark, one per state: from the state to the landmark.
    pub to: Box<[f64]>,
}

/// The file of `column`'s landmarks for the bundle of `manifest`.
pub fn path(manifest: &Path, column: usize) -> PathBuf {
    keyed_file::path(manifest, &format!("landmarks-{column}"))
}

/// What landmarks are measured on: the column, the way they are chosen
/// (`rule`, a number the engine changes with its algorithm) and the
/// containers in order, each by its region id, its package's content hash
/// (which covers its portals and bounds) and its overlay states.
pub fn key<'a>(
    column: usize,
    rule: u32,
    containers: impl IntoIterator<Item = (&'a [u8; 16], &'a str, usize)>,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"wayfarer bundle landmarks");
    hasher.update(&(column as u64).to_le_bytes());
    hasher.update(&rule.to_le_bytes());
    keyed_file::key_containers(&mut hasher, containers);
    *hasher.finalize().as_bytes()
}

impl StoredLandmarks {
    /// Writes the file at `path` for `states` states, replacing one there
    /// only once complete.
    pub fn write(&self, path: &Path, key: &[u8; 32], states: usize) -> std::io::Result<()> {
        debug_assert_eq!(self.from.len(), self.count * states);
        debug_assert_eq!(self.to.len(), self.count * states);
        let mut body = Vec::with_capacity(COUNT_BYTES + (self.from.len() + self.to.len()) * 8);
        body.extend_from_slice(&(self.count as u64).to_le_bytes());
        body.extend_from_slice(&(states as u64).to_le_bytes());
        for value in self.from.iter().chain(&self.to) {
            body.extend_from_slice(&value.to_le_bytes());
        }
        keyed_file::write(path, &MAGIC, key, &body)
    }

    /// The landmarks at `path` for `states` states; `None` when there is no
    /// readable file, or it is damaged or was measured on something other
    /// than `key` names.
    pub fn read(path: &Path, key: &[u8; 32], states: usize) -> Option<Self> {
        let body = keyed_file::read(path, &MAGIC, key)?;
        let (counts, rows) = body.split_at_checked(COUNT_BYTES)?;
        let count = |at: usize| {
            usize::try_from(u64::from_le_bytes(counts[at..at + 8].try_into().ok()?)).ok()
        };
        let landmarks = count(0)?;
        let row_bytes = landmarks.checked_mul(states)?.checked_mul(8)?;
        if count(8)? != states || rows.len() != row_bytes.checked_mul(2)? {
            return None;
        }
        let values = |bytes: &[u8]| {
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|value| f64::from_le_bytes(*value))
                .collect()
        };
        Some(Self {
            count: landmarks,
            from: values(&rows[..row_bytes]),
            to: values(&rows[row_bytes..]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landmarks_read_back_only_whole_and_for_their_key() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("manifest.json");
        let path = path(&manifest, 1);
        assert_eq!(path, dir.path().join("manifest.landmarks-1.bin"));
        let ids = [[1u8; 16], [2u8; 16]];
        let key_of = |rule: u32, last: &str| {
            key(1, rule, [(&ids[0], "aa", 2usize), (&ids[1], last, 1usize)])
        };
        let of = key_of(1, "bb");
        let landmarks = StoredLandmarks {
            count: 2,
            from: [0.0, 1.5, f64::INFINITY, 2.0, 0.0, 3.25].into(),
            to: [0.0, 1.0, 7.0, f64::INFINITY, 0.0, 0.1].into(),
        };
        assert_eq!(StoredLandmarks::read(&path, &of, 3), None);
        landmarks.write(&path, &of, 3).unwrap();
        assert_eq!(
            StoredLandmarks::read(&path, &of, 3),
            Some(landmarks.clone())
        );
        assert_eq!(StoredLandmarks::read(&path, &key_of(2, "bb"), 3), None);
        assert_eq!(StoredLandmarks::read(&path, &key_of(1, "bc"), 3), None);
        assert_eq!(StoredLandmarks::read(&path, &of, 4), None);

        keyed_file::assert_only_whole(&path, || StoredLandmarks::read(&path, &of, 3).is_some());
        // Written over, it reads again, and leaves no other file behind.
        landmarks.write(&path, &of, 3).unwrap();
        assert_eq!(StoredLandmarks::read(&path, &of, 3), Some(landmarks));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
