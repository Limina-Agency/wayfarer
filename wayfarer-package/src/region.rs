//! A package's place in a bundle of regions: its stub nodes, owned by a
//! neighbour, and the portal edges between them and its own nodes
//! (`docs/design/format-3.md`, sections 5.5 and 6).
//!
//! [`seam`] works out those sections for any split of a package's nodes.
//! [`virtual_seam`] applies it to the first cut of a package's own
//! dissection: one half of the nodes stay the region's, the rest become
//! stubs of a virtual neighbour. That exercises the region sections, their
//! checks and portal references on a real graph before any compile writes
//! a real halo (`docs/design/format-3.md`, section 6). The package keeps
//! every node and edge, so it routes exactly as before: an engine opened on
//! one region routes over its stubs, which are real roads.

use crate::cch_order::NO_PARENT;
use crate::format::{
    PORTAL_ENTERING, PackageFile, PortalEdge, PortalRef, REGION_HAS_NODE_OWNER, RegionInfo,
    RegionNeighbour, RoutingPackageError, Section, Sections, cut_rule, to_e7, turn_floor_param,
};
use crate::raw::{RawPackage, RawSection};
use crate::turn_cost;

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
    /// [`Section::RegionNeighbours`]: the neighbours that own the stubs.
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
    region: RegionInfo,
    stubs: Vec<u64>,
    neighbour: RegionNeighbour,
) -> Seam {
    assert_eq!(stubs.len(), view.node_count.div_ceil(64));
    let owner: Vec<Option<u16>> = (0..view.node_count)
        .map(|node| (stubs[node / 64] >> (node % 64) & 1 != 0).then_some(0))
        .collect();
    seam_with_owners(view, region, &owner, vec![neighbour])
}

/// [`seam`] with several neighbours: `owner[node]` is `None` for the
/// region's own nodes and the index into `neighbours` of a stub's owner.
/// Every edge between an owned node and a stub is a portal edge of the
/// stub's owner; each neighbour's counts are filled in.
pub fn seam_with_owners(
    view: &Sections<'_>,
    mut region: RegionInfo,
    owner: &[Option<u16>],
    mut neighbours: Vec<RegionNeighbour>,
) -> Seam {
    assert_eq!(owner.len(), view.node_count);
    let mut stubs = vec![0u64; view.node_count.div_ceil(64)];
    for (node, _) in owner
        .iter()
        .enumerate()
        .filter(|(_, owner)| owner.is_some())
    {
        stubs[node / 64] |= 1 << (node % 64);
    }
    let mut portal_edges = Vec::new();
    let mut portal_refs = Vec::new();
    for neighbour in &mut neighbours {
        neighbour.portal_count = 0;
        neighbour.unmatched_count = 0;
    }
    for edge in 0..view.edge_count {
        let source = owner[view.edge_source(edge) as usize];
        let target = owner[view.edge_target[edge] as usize];
        let (stub, entering) = match (source, target) {
            (Some(stub), None) => (stub, true),
            (None, Some(stub)) => (stub, false),
            _ => continue,
        };
        neighbours[stub as usize].portal_count += 1;
        portal_edges.push(PortalEdge {
            edge: edge as u32,
            neighbour: stub,
            flags: if entering { PORTAL_ENTERING } else { 0 },
        });
        portal_refs.push(view.portal_ref_of_edge(edge));
    }
    let extent = (0..view.node_count as u32)
        .filter(|node| owner[*node as usize].is_none())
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
    Seam {
        region,
        node_owner: stubs,
        portal_edges,
        portal_refs,
        neighbours,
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
    let cut = with_seam(file.storage.bytes(), &seam)?;
    match view.cch_search_columns {
        0 => Ok(cut),
        columns => with_search_arcs(&cut, columns),
    }
}

/// `package` (the bytes of a format-3 package) with `seam`'s sections: the
/// region info replaced, the region sections added or replaced. Search arcs
/// and portal bounds go, since the turns at the stubs no longer count in them
/// ([`with_search_arcs`] makes new ones).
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
    raw.sections
        .retain(|old| !Section::from_id(old.id).is_some_and(Section::counts_turn_floors));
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

/// How a container compile cuts its package (`docs/design/format-3.md`,
/// section 6): the nodes inside `boundary` and farther than `band_m` from it are
/// the container's, those outside and farther are its neighbour's (the
/// halo), and the nodes in the band go to one side or the other by a
/// minimum cut, or by a frozen one.
pub struct ContainerCut<'a> {
    /// The container's nominal border.
    pub boundary: &'a crate::boundary::Boundary,
    /// Half the band's width in metres, at most the boundary's cell size.
    pub band_m: f64,
    /// The halo the input was clipped with, in metres (recorded only).
    pub halo_m: u32,
    pub region_id: [u8; 16],
    pub bundle_id: [u8; 16],
    /// The neighbour that owns every stub.
    pub neighbour_id: [u8; 16],
    /// A package whose portal edges are the cut to keep (the neighbour's,
    /// or this container's previous version); `None` cuts the band anew.
    pub frozen: Option<&'a PackageFile>,
}

/// What [`container_seam`] found besides the sections.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContainerCutReport {
    /// Nodes inside the border beyond the band, outside beyond it, in it.
    pub deep_owned_count: usize,
    pub deep_foreign_count: usize,
    pub band_count: usize,
    /// The minimum cut's size in node pairs (0 for a frozen cut).
    pub cut_pairs: usize,
    /// Frozen portal references this package holds no edge for.
    pub frozen_unresolved: usize,
}

/// The region sections of `file` cut as `cut` says. A new cut is the band's
/// minimum cut in node pairs (unit capacity per pair of nodes an edge
/// joins), taken from the side of the smaller of the two region ids: the
/// band nodes that side reaches in the residual graph are its own. Both
/// containers of a pair compile the same band from their halos, so they
/// draw the same cut whatever their node numbering. A frozen cut is every
/// node pair one of `frozen`'s portal references names: the side of the
/// smaller id owns the band nodes its deep nodes reach without crossing it,
/// as for a new cut, and reaching a deep node of the other side is an error.
pub fn container_seam(
    file: &PackageFile,
    cut: &ContainerCut<'_>,
) -> Result<(Seam, ContainerCutReport), RoutingPackageError> {
    use rayon::prelude::*;
    let base = *file.region_info().ok_or_else(|| {
        RoutingPackageError::Unsupported("a container cut needs a format-3 package".into())
    })?;
    if file.has_section(Section::NodeOwner) {
        return Err(RoutingPackageError::Unsupported(
            "the package is already a region with stubs".into(),
        ));
    }
    if cut.region_id == cut.neighbour_id {
        return Err(RoutingPackageError::Unsupported(
            "a container and its neighbour need different region ids".into(),
        ));
    }
    if !(cut.band_m > 0.0 && cut.band_m <= cut.boundary.cell_m()) {
        return Err(RoutingPackageError::Unsupported(
            "the band must be positive and at most the boundary's cell size".into(),
        ));
    }
    let view = file.view();
    let node_count = view.node_count;
    // 1 deep own, 2 deep foreign, 0 in the band.
    let side: Vec<u8> = (0..node_count as u32)
        .into_par_iter()
        .map(|node| {
            let (lat, lng) = view.node_lat_lng(node);
            if cut.boundary.within(lat, lng, cut.band_m) {
                0
            } else if cut.boundary.contains(lat, lng) {
                1
            } else {
                2
            }
        })
        .collect();
    let mut report = ContainerCutReport::default();
    for s in &side {
        match s {
            1 => report.deep_owned_count += 1,
            2 => report.deep_foreign_count += 1,
            _ => report.band_count += 1,
        }
    }
    let graph = crate::cch_order::NodeGraph::new(view.first_out, view.edge_target);
    // Both rules work from the side of the smaller region id: the band
    // nodes it reaches are its own, the others (pieces of the band that
    // reach neither side included) the other side's.
    let ours_first = cut.region_id < cut.neighbour_id;
    let (source, sink) = if ours_first { (1, 2) } else { (2, 1) };
    let reached: Vec<bool> = match cut.frozen {
        Some(frozen) => {
            let frozen_view = frozen.view();
            let mut cut_pairs = rustc_hash::FxHashSet::default();
            for index in 0..frozen_view.portal_edge_count() {
                let edges = view.edges_of_portal_ref(frozen_view.portal_ref(index));
                if edges.is_empty() {
                    report.frozen_unresolved += 1;
                }
                for edge in edges {
                    let (a, b) = (
                        view.edge_source(edge as usize),
                        view.edge_target[edge as usize],
                    );
                    cut_pairs.insert((a.min(b), a.max(b)));
                }
            }
            let mut reached = vec![false; node_count];
            let mut queue: Vec<u32> = (0..node_count as u32)
                .filter(|node| side[*node as usize] == source)
                .collect();
            for node in &queue {
                reached[*node as usize] = true;
            }
            while let Some(node) = queue.pop() {
                for next in graph.neighbours(node) {
                    if reached[*next as usize]
                        || cut_pairs.contains(&(node.min(*next), node.max(*next)))
                    {
                        continue;
                    }
                    if side[*next as usize] == sink {
                        return Err(RoutingPackageError::Unsupported(format!(
                            "the frozen cut doesn't separate the container from its neighbour \
                             (node {next} is reached)"
                        )));
                    }
                    reached[*next as usize] = true;
                    queue.push(*next);
                }
            }
            reached
        }
        None => {
            let (reached, pairs) = band_min_cut(&graph, &side, source, sink);
            report.cut_pairs = pairs;
            reached
        }
    };
    let owned: Vec<bool> = (0..node_count)
        .map(|node| match side[node] {
            1 => true,
            2 => false,
            _ => reached[node] == ours_first,
        })
        .collect();
    let mut stubs = vec![0u64; node_count.div_ceil(64)];
    for node in (0..node_count).filter(|node| !owned[*node]) {
        stubs[node / 64] |= 1 << (node % 64);
    }
    let region = RegionInfo {
        region_id: cut.region_id,
        bundle_id: cut.bundle_id,
        boundary_hash: cut.boundary.hash(),
        halo_m: cut.halo_m,
        cut_rule: cut_rule::BANDED_MIN_CUT,
        cut_param: cut.band_m.round() as u32,
        ..base
    };
    let neighbour = RegionNeighbour {
        region_id: cut.neighbour_id,
        ..RegionNeighbour::default()
    };
    let mut seam = seam(&view, region, stubs, neighbour);
    if let Some(frozen) = cut.frozen {
        let theirs = portal_refs(&frozen.view());
        let unmatched = seam
            .portal_refs
            .iter()
            .filter(|reference| !theirs.contains(reference))
            .count();
        seam.neighbours[0].identity_hash = hash_bytes(frozen.dataset_hash());
        seam.neighbours[0].unmatched_count = unmatched as u32;
    }
    Ok((seam, report))
}

/// `file` cut as `cut` says: the bytes of the package with the container's
/// region sections ([`container_seam`], [`with_seam`]).
pub fn container_package(
    file: &PackageFile,
    cut: &ContainerCut<'_>,
) -> Result<(Vec<u8>, Seam, ContainerCutReport), RoutingPackageError> {
    let (seam, report) = container_seam(file, cut)?;
    let bytes = with_seam(file.storage.bytes(), &seam)?;
    Ok((bytes, seam, report))
}

/// A 64-digit hex hash as bytes (zero when it isn't one).
fn hash_bytes(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    if hex.len() == 64 {
        for (at, byte) in out.iter_mut().enumerate() {
            match u8::from_str_radix(&hex[2 * at..2 * at + 2], 16) {
                Ok(value) => *byte = value,
                Err(_) => return [0; 32],
            }
        }
    }
    out
}

/// A view's portal references, as a set.
fn portal_refs(view: &Sections<'_>) -> rustc_hash::FxHashSet<PortalRef> {
    (0..view.portal_edge_count())
        .map(|index| view.portal_ref(index))
        .collect()
}

/// How two regions' portal tables agree ([`match_portals`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PortalMatch {
    /// References both tables hold, entering on one side and leaving on the
    /// other.
    pub matched: usize,
    /// References both hold in the same direction (a cut they disagree on).
    pub same_direction: usize,
    /// References only the first, or only the second, holds.
    pub only_first: usize,
    pub only_second: usize,
}

/// How the portal tables of two neighbouring regions agree: a seam both
/// compiled the same way lists the same references, each entering one
/// region and leaving the other.
pub fn match_portals(first: &Sections<'_>, second: &Sections<'_>) -> PortalMatch {
    let entering = |view: &Sections<'_>| {
        (0..view.portal_edge_count())
            .map(|index| (view.portal_ref(index), view.portal_edge(index).entering()))
            .collect::<rustc_hash::FxHashMap<_, _>>()
    };
    let (a, b) = (entering(first), entering(second));
    let mut result = PortalMatch::default();
    for (reference, enters) in &a {
        match b.get(reference) {
            Some(other) if other != enters => result.matched += 1,
            Some(_) => result.same_direction += 1,
            None => result.only_first += 1,
        }
    }
    result.only_second = b
        .keys()
        .filter(|reference| !a.contains_key(reference))
        .count();
    result
}

/// The band's minimum cut between the nodes labelled `source` and `sink`
/// in `side` (band nodes are 0): unit capacity per node pair, Dinic's
/// algorithm on the band nodes with every source node merged into one and
/// every sink node into another. Returns, per node, whether the source
/// reaches it in the residual graph (the cut nearest the source, the same
/// for every maximum flow), and the cut's size.
fn band_min_cut(
    graph: &crate::cch_order::NodeGraph,
    side: &[u8],
    source: u8,
    sink: u8,
) -> (Vec<bool>, usize) {
    let node_count = side.len();
    // Local ids: 0 the source, 1 the sink, then the band nodes.
    let mut local = vec![u32::MAX; node_count];
    let mut band = Vec::new();
    for node in 0..node_count {
        if side[node] == 0 {
            local[node] = 2 + band.len() as u32;
            band.push(node as u32);
        }
    }
    let to_local = |node: u32| match side[node as usize] {
        0 => local[node as usize],
        s if s == source => 0,
        s if s == sink => 1,
        _ => u32::MAX,
    };
    // Arcs: each undirected pair as two arcs of capacity 1, twins.
    let mut ends: Vec<(u32, u32)> = Vec::new();
    let mut add_pair = |a: u32, b: u32| {
        if a != b && a != u32::MAX && b != u32::MAX {
            ends.push((a, b));
        }
    };
    for &node in &band {
        let a = local[node as usize];
        for &next in graph.neighbours(node) {
            // Band–band pairs once (from the smaller node), band–labelled
            // pairs from the band side.
            if side[next as usize] == 0 && next < node {
                continue;
            }
            add_pair(a, to_local(next));
        }
    }
    // Source and sink nodes that touch directly: such a pair is always cut.
    let mut direct = 0usize;
    for node in 0..node_count as u32 {
        if side[node as usize] == source {
            direct += graph
                .neighbours(node)
                .iter()
                .filter(|next| side[**next as usize] == sink)
                .count();
        }
    }
    let local_count = 2 + band.len();
    let mut degree = vec![0u32; local_count + 1];
    for (a, b) in &ends {
        degree[*a as usize] += 1;
        degree[*b as usize] += 1;
    }
    let mut first = vec![0u32; local_count + 1];
    for i in 0..local_count {
        first[i + 1] = first[i] + degree[i];
    }
    let mut fill = first.clone();
    let arc_count = first[local_count] as usize;
    let mut head = vec![0u32; arc_count];
    let mut twin = vec![0u32; arc_count];
    for (a, b) in &ends {
        let (x, y) = (fill[*a as usize], fill[*b as usize]);
        head[x as usize] = *b;
        head[y as usize] = *a;
        twin[x as usize] = y;
        twin[y as usize] = x;
        fill[*a as usize] += 1;
        fill[*b as usize] += 1;
    }
    drop(ends);
    // Residual capacity: 1 + flow in the reverse direction.
    let mut residual = vec![1i32; arc_count];
    let mut level = vec![u32::MAX; local_count];
    let mut cursor = vec![0u32; local_count];
    let mut queue = Vec::with_capacity(local_count);
    let mut flow = 0usize;
    loop {
        level.fill(u32::MAX);
        level[0] = 0;
        queue.clear();
        queue.push(0u32);
        let mut at = 0;
        while at < queue.len() {
            let u = queue[at] as usize;
            at += 1;
            for arc in first[u]..first[u + 1] {
                let v = head[arc as usize] as usize;
                if residual[arc as usize] > 0 && level[v] == u32::MAX {
                    level[v] = level[u] + 1;
                    queue.push(v as u32);
                }
            }
        }
        if level[1] == u32::MAX {
            break;
        }
        cursor.copy_from_slice(&first[..local_count]);
        // Blocking flow: unit augmenting paths by iterative depth-first search.
        let mut path: Vec<u32> = Vec::new();
        loop {
            let mut u = 0usize;
            path.clear();
            let found = loop {
                if u == 1 {
                    break true;
                }
                let mut advanced = false;
                while cursor[u] < first[u + 1] {
                    let arc = cursor[u] as usize;
                    let v = head[arc] as usize;
                    if residual[arc] > 0 && level[v] == level[u] + 1 {
                        path.push(arc as u32);
                        u = v;
                        advanced = true;
                        break;
                    }
                    cursor[u] += 1;
                }
                if !advanced {
                    if u == 0 {
                        break false;
                    }
                    // Dead end: retreat and skip the arc that led here.
                    level[u] = u32::MAX;
                    let arc = path.pop().unwrap() as usize;
                    u = head[twin[arc] as usize] as usize;
                    cursor[u] += 1;
                }
            };
            if !found {
                break;
            }
            for arc in &path {
                residual[*arc as usize] -= 1;
                residual[twin[*arc as usize] as usize] += 1;
            }
            flow += 1;
        }
    }
    // The source's side: what it reaches in the residual graph.
    let mut reach_local = vec![false; local_count];
    reach_local[0] = true;
    queue.clear();
    queue.push(0);
    let mut at = 0;
    while at < queue.len() {
        let u = queue[at] as usize;
        at += 1;
        for arc in first[u]..first[u + 1] {
            let v = head[arc as usize] as usize;
            if residual[arc as usize] > 0 && !reach_local[v] {
                reach_local[v] = true;
                queue.push(v as u32);
            }
        }
    }
    let reached = (0..node_count)
        .map(|node| match side[node] {
            0 => reach_local[local[node] as usize],
            s => s == source,
        })
        .collect();
    (reached, flow + direct)
}

/// Distances in cost column `column`'s stored CCH metric (or its search arcs,
/// [`crate::search_arcs`]) from each of `sources` to each of `targets`
/// (package nodes), row-major, `f64::INFINITY` for none; `None` when the
/// package stores neither for the column. These are exact shortest distances of a metric no higher
/// than the column without turn costs, so lower bounds on route costs.
///
/// An up-down shortest path meets at a common elimination-tree ancestor, so
/// each target's search up its ancestors (along the down weights) is
/// bucketed at every ancestor, and each source's search up its ancestors
/// (along the up weights) scans the buckets it meets.
pub fn cch_distances(
    view: &Sections<'_>,
    column: usize,
    sources: &[u32],
    targets: &[u32],
) -> Option<Vec<f64>> {
    use rayon::prelude::*;
    // Either means nodes are numbered by rank.
    let arcs = view.stored_search_arcs(column);
    let metric = view
        .stored_cch_metric(column)
        .filter(|_| view.cch_first_up.len() == view.node_count + 1);
    if arcs.is_none() && metric.is_none() {
        return None;
    }
    let search = |node: u32, reversed: bool, space: &mut Vec<(u32, f64)>| match (&arcs, metric) {
        (Some(arcs), _) => arcs.search_up(node, reversed, space),
        (None, Some((up, down))) => {
            elimination_search(view, node, if reversed { down } else { up }, space);
        }
        (None, None) => space.clear(),
    };
    let mut buckets = rustc_hash::FxHashMap::<u32, Vec<(u32, f64)>>::default();
    let mut space = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        search(*target, true, &mut space);
        for (ancestor, distance) in &space {
            if distance.is_finite() {
                buckets
                    .entry(*ancestor)
                    .or_default()
                    .push((index as u32, *distance));
            }
        }
    }
    let rows: Vec<Vec<f64>> = sources
        .par_iter()
        .map_init(Vec::new, |space, source| {
            let mut row = vec![f64::INFINITY; targets.len()];
            search(*source, false, space);
            for (ancestor, distance) in space.iter() {
                if !distance.is_finite() {
                    continue;
                }
                for (index, rest) in buckets.get(ancestor).into_iter().flatten() {
                    let value = distance + rest;
                    if value < row[*index as usize] {
                        row[*index as usize] = value;
                    }
                }
            }
            row
        })
        .collect();
    Some(rows.concat())
}

/// The search from `node` up its elimination-tree ancestors, in rank order:
/// (ancestor, distance) into `out`, with `weights[arc]` the cost of each
/// upward arc in the direction searched. Every upward arc of a node on the
/// path leads to a later node on it.
fn elimination_search(view: &Sections<'_>, node: u32, weights: &[f32], out: &mut Vec<(u32, f64)>) {
    let first_up = view.cch_first_up;
    let up_head = view.cch_up_head;
    let parent = |x: u32| {
        let arcs = first_up[x as usize] as usize..first_up[x as usize + 1] as usize;
        (!arcs.is_empty()).then(|| up_head[arcs.start])
    };
    out.clear();
    let mut x = Some(node);
    while let Some(ancestor) = x {
        out.push((ancestor, f64::INFINITY));
        x = parent(ancestor);
    }
    out[0].1 = 0.0;
    for i in 0..out.len() {
        let (x, dx) = out[i];
        if !dx.is_finite() {
            continue;
        }
        let arcs = first_up[x as usize] as usize..first_up[x as usize + 1] as usize;
        // The path is in rank order, and so are a node's upward arcs.
        let mut j = i + 1;
        for (head, weight) in up_head[arcs.clone()].iter().zip(&weights[arcs]) {
            while out[j].0 < *head {
                j += 1;
            }
            let value = dx + f64::from(*weight);
            if value < out[j].1 {
                out[j].1 = value;
            }
        }
    }
}

/// The largest f32 at or below `value`.
fn round_down(value: f64) -> f32 {
    let rounded = value as f32;
    if f64::from(rounded) > value {
        rounded.next_down()
    } else {
        rounded
    }
}

/// A region's portal bounds ([`Section::PortalBound`]) for every column
/// whose CCH metric it stores: the columns as a bitmask, and per column in
/// column order the bounds from each entering portal edge's source (a stub)
/// to each leaving portal edge's source (an owned node), entering ×
/// leaving, row-major, rounded down, with the least cost of the turn onto the
/// leaving edge ([`turn_cost::entry_turn_floor`]). A row so covers its
/// entering edge and the rest of the way to where the leaving edge starts,
/// so bounds chained through matching portals of neighbouring regions count
/// each crossing once. `None` without portals or stored metrics.
pub fn portal_bounds(view: &Sections<'_>) -> Option<(u32, Vec<f32>)> {
    let (entering, leaving) = view.portal_sides();
    if entering.is_empty() && leaving.is_empty() {
        return None;
    }
    let source = |index: &u32| view.edge_source(view.portal_edge(*index as usize).edge as usize);
    let sources: Vec<u32> = entering.iter().map(source).collect();
    let targets: Vec<u32> = leaving.iter().map(source).collect();
    let onto = leaving_turn_floors(view, &leaving);
    let mut columns = 0u32;
    let mut bounds = Vec::new();
    for column in 0..32 {
        if (view.cch_metric_columns | view.flat_search_columns()) & (1 << column) == 0 {
            continue;
        }
        let distances = cch_distances(view, column, &sources, &targets)?;
        // One a leaving edge in each row.
        let onto = onto.iter().cycle();
        bounds.extend(
            distances
                .into_iter()
                .zip(onto)
                .map(|(distance, onto)| round_down(distance + onto)),
        );
        columns |= 1 << column;
    }
    (columns != 0).then_some((columns, bounds))
}

/// The least cost of the turn onto each of the `leaving` portal edges.
pub(crate) fn leaving_turn_floors(view: &Sections<'_>, leaving: &[u32]) -> Vec<f64> {
    let floor =
        |index: &u32| turn_cost::entry_turn_floor(view, view.portal_edge(*index as usize).edge);
    leaving
        .iter()
        .map(|index| f64::from(floor(index)))
        .collect()
}

/// `package` with the search arcs ([`crate::search_arcs`]) of the cost columns
/// in `columns` (a bitmask) and the portal bounds they give
/// ([`portal_bounds`]), replacing any it has. A container needs its stub
/// nodes ([`with_seam`]) first: the turns there count in its neighbour. A
/// column whose arcs outgrow their layout is left out. Both are derived
/// data, so the identity stays.
pub fn with_search_arcs(package: &[u8], columns: u32) -> Result<Vec<u8>, RoutingPackageError> {
    use crate::cch::{CchArcs, CchGraph, CustomizationArrays};
    let file = PackageFile::from_bytes(package)?;
    let view = file.view();
    let edges = view.edge_count;
    let column_count = view.edge_cost.len().checked_div(edges).unwrap_or(0);
    if !view.nodes_by_rank || column_count >= 32 || columns >> column_count != 0 {
        return Err(RoutingPackageError::Unsupported(
            "search arcs need nodes numbered by rank and stored cost columns".into(),
        ));
    }
    let graph = CchGraph {
        first_out: view.first_out,
        edge_target: view.edge_target,
        lone_in_edge: view.lone_in_edge,
        lone_in_present: view.lone_in_present,
    };
    let arcs = CchArcs::build(&graph, None);
    let (mut stored, mut parts) = (0u32, Vec::new());
    if let Some(arcs) = &arcs
        && let Some(arrays) = CustomizationArrays::build(&graph, arcs)
    {
        let floors = turn_cost::turn_floors(&view);
        for column in (0..column_count).filter(|column| columns & (1 << column) != 0) {
            let cost = &view.edge_cost[column * edges..(column + 1) * edges];
            if let Some(part) = crate::search_arcs::build(arcs, &arrays, cost, &floors) {
                stored |= 1 << column;
                parts.push(part);
            }
        }
    }
    let portals = view.portal_edge_count() != 0;
    drop(arcs);
    drop(file);
    let words = crate::search_arcs::section(&parts);
    drop(parts);
    let bytes = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let package = with_floored_section(package, Section::CchSearchArcs, stored, bytes)?;
    if !portals {
        return Ok(package);
    }
    let bounds = portal_bounds(&PackageFile::from_bytes(&package)?.view());
    let (stored, bounds) = bounds.unwrap_or_default();
    let bytes = bounds
        .iter()
        .flat_map(|bound| bound.to_le_bytes())
        .collect();
    with_floored_section(&package, Section::PortalBound, stored, bytes)
}

/// `package` with `section` ([`Section::counts_turn_floors`]) holding `bytes`
/// for `columns`, or without it for no column.
fn with_floored_section(
    package: &[u8],
    section: Section,
    columns: u32,
    bytes: Vec<u8>,
) -> Result<Vec<u8>, RoutingPackageError> {
    let mut raw = RawPackage::parse(package)
        .ok_or_else(|| RoutingPackageError::Invalid("not a format-3 package".into()))?;
    raw.sections.retain(|old| old.id != section.id());
    if columns != 0 {
        let new = RawSection {
            id: section.id(),
            param: turn_floor_param(columns),
            flags: section.format_3_flags(),
            element_bytes: section.element_bytes() as u32,
            bytes,
        };
        let at = raw.sections.partition_point(|old| old.id < new.id);
        raw.sections.insert(at, new);
    }
    Ok(raw.encode())
}
