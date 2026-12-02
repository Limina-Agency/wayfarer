//! A package's place in a bundle of regions: its stub nodes, owned by a
//! neighbour, and the portal edges between them and its own nodes
//! (`docs/design/format-3.md`, sections 5.5 and 6).
//!
//! [`seam`] works out those sections for any split of a package's nodes.
//! [`virtual_seam`] applies it to the first cut of a package's own
//! dissection: one half of the nodes stay the region's, the rest become
//! stubs of a virtual neighbour. That exercises the region sections, their
//! checks and portal references on a real graph before any compile writes
//! a real halo (`analysis/dataset-architecture.md`, R1). The package keeps
//! every node and edge, so it routes exactly as before: an engine opened on
//! one region routes over its stubs, which are real roads.

use crate::cch_order::NO_PARENT;
use crate::format::{
    PORTAL_ENTERING, PackageFile, PortalEdge, PortalRef, REGION_HAS_NODE_OWNER, RegionInfo,
    RegionNeighbour, RoutingPackageError, Section, Sections, cut_rule, to_e7,
};
use crate::raw::{RawPackage, RawSection};

/// The region sections of a split of a package's nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seam {
    /// The package's region info, with the owned nodes' extent and
    /// [`REGION_HAS_NODE_OWNER`].
    pub region: RegionInfo,
    /// [`Section::NodeOwner`]: the stubs' bits.
    pub node_owner: Vec<u64>,
    /// [`Section::PortalEdge`], sorted by edge.
    pub portal_edges: Vec<PortalEdge>,
    /// [`Section::PortalRef`], in portal edge order.
    pub portal_refs: Vec<PortalRef>,
    /// [`Section::RegionNeighbours`]: one neighbour, which owns every stub.
    pub neighbours: Vec<RegionNeighbour>,
}

/// The region sections of `view` when the nodes whose bits `stubs` sets
/// (`[node / 64]`, bit `node % 64`) belong to `neighbour` and the others to
/// the region `region` describes: every edge between an owned node and a
/// stub is a portal edge of that neighbour, named by its way and the OSM
/// nodes of its ends. The extent becomes the owned nodes' and the flags gain
/// [`REGION_HAS_NODE_OWNER`]; `neighbour`'s counts are filled in.
pub fn seam(
    view: &Sections<'_>,
    mut region: RegionInfo,
    stubs: Vec<u64>,
    mut neighbour: RegionNeighbour,
) -> Seam {
    assert_eq!(stubs.len(), view.node_count.div_ceil(64));
    let is_stub = |node: u32| stubs[node as usize / 64] >> (node % 64) & 1 != 0;
    let mut portal_edges = Vec::new();
    let mut portal_refs = Vec::new();
    for edge in 0..view.edge_count {
        let source_stub = is_stub(view.edge_source(edge));
        if source_stub == is_stub(view.edge_target[edge]) {
            continue;
        }
        portal_edges.push(PortalEdge {
            edge: edge as u32,
            neighbour: 0,
            flags: if source_stub { PORTAL_ENTERING } else { 0 },
        });
        portal_refs.push(view.portal_ref_of_edge(edge));
    }
    let extent = (0..view.node_count as u32)
        .filter(|node| !is_stub(*node))
        .map(|node| {
            let (lat, lng) = view.node_lat_lng(node);
            (to_e7(lat), to_e7(lng))
        })
        .fold(None, |extent: Option<[i32; 4]>, (lat, lng)| {
            Some(match extent {
                None => [lat, lng, lat, lng],
                Some([a, b, c, d]) => [a.min(lat), b.min(lng), c.max(lat), d.max(lng)],
            })
        })
        .unwrap_or_default();
    region.extent_e7 = extent;
    region.flags |= REGION_HAS_NODE_OWNER;
    neighbour.portal_count = portal_edges.len() as u32;
    neighbour.unmatched_count = 0;
    Seam {
        region,
        node_owner: stubs,
        portal_edges,
        portal_refs,
        neighbours: vec![neighbour],
    }
}

/// The nodes of the first child (in rank order) of the top cut of `file`'s
/// dissection tree ([`Section::CchCellTree`]): a rank range, so a node id
/// range. The top cut is the first tree node with a separator, reached from
/// the root through the largest child: a root without a separator only
/// groups connected components. `None` when the package stores no tree or
/// no tree node has a separator and two children.
pub fn dissection_half(file: &PackageFile) -> Option<std::ops::Range<u32>> {
    let tree = file.cell_tree();
    let root = tree.len().checked_sub(1)?;
    debug_assert_eq!(tree[root].parent, NO_PARENT);
    let mut children = vec![Vec::new(); tree.len()];
    for (index, entry) in tree.iter().enumerate().take(root) {
        children[entry.parent as usize].push(index);
    }
    let mut at = root;
    loop {
        let entry = tree[at];
        if entry.separator_start < entry.end_rank && children[at].len() >= 2 {
            let child = tree[children[at][0]];
            return Some(child.first_rank..child.end_rank);
        }
        at = *children[at].iter().max_by_key(|child| {
            (
                tree[**child].end_rank - tree[**child].first_rank,
                usize::MAX - **child,
            )
        })?;
    }
}

/// The region ids of a virtual seam of a package with dataset hash
/// `dataset_hash`: the bundle's, then the regions of sides 0 and 1.
fn virtual_seam_ids(dataset_hash: &str) -> ([u8; 16], [u8; 16], [u8; 16]) {
    let id = |what: &[u8]| {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"wayfarer virtual seam\0");
        hasher.update(dataset_hash.as_bytes());
        hasher.update(what);
        <[u8; 16]>::try_from(&hasher.finalize().as_bytes()[..16]).unwrap()
    };
    (id(b"bundle"), id(b"side 0"), id(b"side 1"))
}

/// `file` (format 3, nodes numbered by rank) as one region of a virtual
/// seam along the top cut of its dissection: side 0 owns the cut's first
/// child ([`dissection_half`]), side 1 every other node (the other children,
/// the separator, the chains and the small components), and each side's
/// stubs are the other's nodes. Both sides list the same portal edges, in
/// opposite directions. The bytes of the new package: the same
/// sections with the region info replaced and the stubs, portal edges,
/// portal references and the neighbour added. Region and bundle ids derive
/// from the package's dataset hash, so both sides of a package name each
/// other; the neighbour's identity hash is zero, as no separate package was
/// matched.
pub fn virtual_seam(file: &PackageFile, side: usize) -> Result<Vec<u8>, RoutingPackageError> {
    if file.region_info().is_none() || file.cell_tree().is_empty() {
        return Err(RoutingPackageError::Unsupported(
            "a virtual seam needs a format-3 package with nodes numbered by rank".into(),
        ));
    }
    if file.has_section(Section::NodeOwner) {
        return Err(RoutingPackageError::Unsupported(
            "the package is already a region with stubs".into(),
        ));
    }
    if side > 1 {
        return Err(RoutingPackageError::Unsupported(format!(
            "a virtual seam has sides 0 and 1, not {side}"
        )));
    }
    let half = dissection_half(file).ok_or_else(|| {
        RoutingPackageError::Unsupported("the package's dissection has no cut".into())
    })?;
    let view = file.view();
    let mut stubs = vec![0u64; view.node_count.div_ceil(64)];
    for node in (0..view.node_count as u32).filter(|node| half.contains(node) == (side == 1)) {
        stubs[node as usize / 64] |= 1 << (node % 64);
    }
    let (bundle_id, side_0, side_1) = virtual_seam_ids(file.dataset_hash());
    let (own, other) = if side == 0 {
        (side_0, side_1)
    } else {
        (side_1, side_0)
    };
    let region = RegionInfo {
        region_id: own,
        bundle_id,
        cut_rule: cut_rule::DISSECTION_CELL,
        cut_param: 1,
        ..*file.region_info().unwrap()
    };
    let neighbour = RegionNeighbour {
        region_id: other,
        ..RegionNeighbour::default()
    };
    let seam = seam(&view, region, stubs, neighbour);
    with_seam(file.storage.bytes(), &seam)
}

/// `package` (the bytes of a format-3 package) with `seam`'s sections: the
/// region info replaced, the region sections added or replaced.
pub fn with_seam(package: &[u8], seam: &Seam) -> Result<Vec<u8>, RoutingPackageError> {
    let mut raw = RawPackage::parse(package)
        .ok_or_else(|| RoutingPackageError::Invalid("not a format-3 package".into()))?;
    let section = |section: Section, bytes: Vec<u8>| RawSection {
        id: section.id(),
        param: 0,
        flags: section.format_3_flags(),
        element_bytes: section.element_bytes() as u32,
        bytes,
    };
    let added = [
        section(Section::RegionInfo, seam.region.to_bytes().to_vec()),
        section(
            Section::RegionNeighbours,
            seam.neighbours.iter().flat_map(|n| n.to_bytes()).collect(),
        ),
        section(
            Section::NodeOwner,
            seam.node_owner
                .iter()
                .flat_map(|bits| bits.to_le_bytes())
                .collect(),
        ),
        section(
            Section::PortalEdge,
            seam.portal_edges
                .iter()
                .flat_map(|p| p.to_bytes())
                .collect(),
        ),
        section(
            Section::PortalRef,
            seam.portal_refs.iter().flat_map(|r| r.to_bytes()).collect(),
        ),
    ];
    for new in added {
        match raw.sections.iter().position(|old| old.id == new.id) {
            Some(at) => raw.sections[at] = new,
            None => {
                let at = raw
                    .sections
                    .iter()
                    .position(|old| (old.id, old.param) > (new.id, new.param))
                    .unwrap_or(raw.sections.len());
                raw.sections.insert(at, new);
            }
        }
    }
    Ok(raw.encode())
}
