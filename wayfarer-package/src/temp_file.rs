//! Writing a file in place through a temp file of its own beside it, which
//! is then renamed over the file.
//!
//! The temp file's name is unique to the writer and it is created
//! exclusively, so two writers of one path (two compiles given the same
//! output) never share it: each renames its own, complete file into place
//! and the last one wins. With one fixed name (`<path>.tmp`) the second
//! writer truncated and wrote through the first one's file, which could
//! already be in place by then.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Creates a new file beside `path` to write it through:
/// `<path>.<process>-<n>.<suffix>`, opened for reading and writing.
pub fn create_beside(path: &Path, suffix: &str) -> std::io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut last = None;
    // A name can be taken only by a file a crashed process with the same id
    // left: the next number is then free.
    for _ in 0..64 {
        let mut name = OsString::from(path.as_os_str());
        name.push(format!(
            ".{}-{}.{suffix}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let temp = PathBuf::from(name);
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.expect("a name was tried"))
}

/// Writes `bytes` to `path` through a file of [`create_beside`] (synced,
/// then renamed over `path`), so `path` holds either its old bytes or all
/// of these. On an error the temp file is removed.
pub fn write(path: &Path, bytes: &[u8], suffix: &str) -> std::io::Result<()> {
    let (temp, mut file) = create_beside(path, suffix)?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            drop(file);
            std::fs::rename(&temp, path)
        });
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_writer_gets_a_temp_file_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.json");
        let (first, _a) = create_beside(&path, "tmp").unwrap();
        let (second, _b) = create_beside(&path, "tmp").unwrap();
        assert_ne!(first, second);
        let name = first.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with("out.json.") && name.ends_with(".tmp"),
            "{name}"
        );
    }

    #[test]
    fn write_replaces_the_file_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.json");
        std::fs::write(&path, b"old").unwrap();
        write(&path, b"new", "partial").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
