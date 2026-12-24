//! Where a bundle's portals lie in its containers' graphs, on disk: per
//! container, the source node of each portal edge, and by cost column where
//! what a search up from those nodes reads lies in the package's contraction
//! hierarchy (`docs/design/format-3.md`, section 6). Every route starts each container's potential from the same
//! nodes. Finding them reads the packages one small piece after another;
//! with this file a route knows at once what to ask the disk for.
//!
//! The file sits beside the manifest ([`path`]) and is derived data, as the
//! landmarks are (`bundle_landmarks`). Its body, little-endian u32: per
//! container the counts of entering edges, leaving edges, ancestor lists and
//! border lists, the entering edges' sources, the leaving edges' sources and
//! turn floors (f32), then per ancestor list its columns, its count of runs
//! and the runs, four numbers each, and per border list its column, its
//! count of nodes and the nodes.

use std::path::{Path, PathBuf};

use crate::keyed_file;

/// The file's first bytes; the fifth is the layout's version.
pub const MAGIC: [u8; 8] = *b"WFBP\x01\0\0\0";

/// Nodes next to each other by rank with what the package stores of their
/// upward arcs, which lies next to each other too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AncestorRun {
    /// The first rank and the one past the last.
    pub ranks: [u32; 2],
    /// Where their arcs start and end: in arcs of the stored topology, or in
    /// words of the column's search arcs ([`crate::search_arcs`]).
    pub arcs: [u32; 2],
}

/// What a search up from any of a container's portals can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ancestors {
    /// The cost columns it is for, as a bitmask: one with search arcs, or
    /// all those that use the stored topology.
    pub columns: u32,
    /// The nodes such searches reach, and what lies in small gaps between
    /// them.
    pub runs: Vec<AncestorRun>,
}

/// One container's portals.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainerPortals {
    /// The source node of each entering portal edge, in the bounds' order.
    pub entering: Vec<u32>,
    /// The source node of each leaving portal edge, in the bounds' order.
    pub leaving: Vec<u32>,
    /// By leaving portal edge: the least cost of the turn onto it, which the
    /// container it crosses into can't see ([`crate::turn_cost`]).
    pub leaving_floors: Vec<f32>,
    /// By column, those nodes' ancestors.
    pub ancestors: Vec<Ancestors>,
    /// By cost column: the nodes inside a road piece
    /// ([`crate::format::PieceKinds`]) that a portal edge touches,
    /// ascending.
    pub border: Vec<(u32, Vec<u32>)>,
}

impl ContainerPortals {
    /// The portals' ancestors for searches on cost column `column`; none
    /// when they aren't stored.
    pub fn ancestors_of(&self, column: usize) -> &[AncestorRun] {
        let bit = 1u32.checked_shl(column as u32).unwrap_or(0);
        self.ancestors
            .iter()
            .find(|ancestors| ancestors.columns & bit != 0)
            .map_or(&[], |ancestors| &ancestors.runs)
    }
}

/// The file for the bundle of `manifest`.
pub fn path(manifest: &Path) -> PathBuf {
    keyed_file::path(manifest, "portals")
}

/// What the file is made from: the way runs are joined (`rule`, a number the
/// engine changes with it) and the containers in order, each by its region
/// id, its package's content hash and its portal edges.
pub fn key<'a>(
    rule: u32,
    containers: impl IntoIterator<Item = (&'a [u8; 16], &'a str, usize)>,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"wayfarer bundle portals");
    hasher.update(&rule.to_le_bytes());
    keyed_file::key_containers(&mut hasher, containers);
    *hasher.finalize().as_bytes()
}

/// Writes the file at `path`, replacing one there only once complete.
pub fn write(path: &Path, key: &[u8; 32], containers: &[ContainerPortals]) -> std::io::Result<()> {
    let mut body = Vec::new();
    let mut put = |value: u32| body.extend_from_slice(&value.to_le_bytes());
    for container in containers {
        let counts = [
            container.entering.len(),
            container.leaving.len(),
            container.ancestors.len(),
            container.border.len(),
        ];
        for count in counts {
            put(u32::try_from(count).map_err(std::io::Error::other)?);
        }
        container.entering.iter().for_each(|node| put(*node));
        container.leaving.iter().for_each(|node| put(*node));
        let floors = container.leaving_floors.iter();
        floors.for_each(|floor| put(floor.to_bits()));
        for ancestors in &container.ancestors {
            put(ancestors.columns);
            put(u32::try_from(ancestors.runs.len()).map_err(std::io::Error::other)?);
            for run in &ancestors.runs {
                run.ranks.into_iter().chain(run.arcs).for_each(&mut put);
            }
        }
        for (column, nodes) in &container.border {
            put(*column);
            put(u32::try_from(nodes.len()).map_err(std::io::Error::other)?);
            nodes.iter().for_each(|node| put(*node));
        }
    }
    keyed_file::write(path, &MAGIC, key, &body)
}

/// The portals of `containers` containers at `path`; `None` when there is
/// no readable file, or it is damaged or was made from something other than
/// `key` names.
pub fn read(path: &Path, key: &[u8; 32], containers: usize) -> Option<Vec<ContainerPortals>> {
    let body = keyed_file::read(path, &MAGIC, key)?;
    let (words, []) = body.as_chunks::<4>() else {
        return None;
    };
    let mut words = words.iter().map(|word| u32::from_le_bytes(*word));
    let mut take = |count: usize| {
        let taken = words.by_ref().take(count).collect::<Vec<_>>();
        (taken.len() == count).then_some(taken)
    };
    let read = (0..containers)
        .map(|_| {
            let counts = take(4)?;
            Some(ContainerPortals {
                entering: take(counts[0] as usize)?,
                leaving: take(counts[1] as usize)?,
                leaving_floors: take(counts[1] as usize)?
                    .into_iter()
                    .map(f32::from_bits)
                    .collect(),
                ancestors: (0..counts[2])
                    .map(|_| {
                        let head = take(2)?;
                        let runs = take((head[1] as usize).checked_mul(4)?)?;
                        Some(Ancestors {
                            columns: head[0],
                            runs: runs
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .map(|[from, to, first, last]| AncestorRun {
                                    ranks: [*from, *to],
                                    arcs: [*first, *last],
                                })
                                .collect(),
                        })
                    })
                    .collect::<Option<_>>()?,
                border: (0..counts[3])
                    .map(|_| {
                        let head = take(2)?;
                        Some((head[0], take(head[1] as usize)?))
                    })
                    .collect::<Option<_>>()?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    take(1).is_none().then_some(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portals_read_back_only_whole_and_for_their_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = path(&dir.path().join("manifest.json"));
        assert_eq!(path, dir.path().join("manifest.portals.bin"));
        let of = |rule: u32, last: &str| {
            key(
                rule,
                [(&[1u8; 16], "aa", 3usize), (&[2u8; 16], last, 0usize)],
            )
        };
        let containers = vec![
            ContainerPortals {
                entering: vec![4, 9],
                leaving: vec![7],
                leaving_floors: vec![12.5],
                ancestors: vec![
                    Ancestors {
                        columns: 0b101,
                        runs: vec![
                            AncestorRun {
                                ranks: [4, 10],
                                arcs: [20, 31],
                            },
                            AncestorRun {
                                ranks: [90, 91],
                                arcs: [400, 400],
                            },
                        ],
                    },
                    Ancestors {
                        columns: 0b10,
                        runs: Vec::new(),
                    },
                ],
                border: vec![(0, vec![3, 4, 8]), (2, Vec::new())],
            },
            ContainerPortals::default(),
        ];
        assert_eq!(containers[0].ancestors_of(2).len(), 2);
        assert!(containers[0].ancestors_of(1).is_empty());
        assert!(containers[0].ancestors_of(32).is_empty());
        let key = of(1, "bb");
        assert_eq!(read(&path, &key, 2), None);
        write(&path, &key, &containers).unwrap();
        assert_eq!(read(&path, &key, 2).as_ref(), Some(&containers));
        assert_eq!(read(&path, &of(2, "bb"), 2), None);
        assert_eq!(read(&path, &of(1, "bc"), 2), None);
        assert_eq!(read(&path, &key, 1), None);
        assert_eq!(read(&path, &key, 3), None);
        keyed_file::assert_only_whole(&path, || read(&path, &key, 2).is_some());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
