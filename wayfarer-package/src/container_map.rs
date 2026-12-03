//! A container map: how a dataset is cut into the containers of a bundle,
//! frozen once computed (`docs/design/format-3.md`, section 6).
//!
//! [`partition`] cuts a compiled package along its own nested dissection
//! ([`Section::CchCellTree`]): a cell with at most the target number of
//! edges is a container, a bigger one gives way to its children, and the
//! separators and chains of the cells that were split go to the container
//! they first reach. Containers far below the target are merged into the
//! neighbour they share the most node pairs with. The map stores the cut as
//! the node pairs between containers, each named by the [`PortalRef`] of an
//! edge that joins them and the containers that own its two ends, plus an
//! anchor (an OSM node) for each piece of a container that touches no cut.
//! It names nothing by package ids, so a container compiled from any input
//! that holds it whole finds the same nodes ([`map_seam`]).
//!
//! [`map_seam`] cuts a container's package by the map: the cut's ends are
//! labelled with their containers, every other node takes the label of the
//! nodes it reaches without crossing the cut, and the nodes labelled with
//! the container are its own. Every other node is a stub; a portal edge's
//! stub names the neighbour that owns it, so a container may have several.

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use crate::cch_order::{NO_PARENT, NodeGraph};
use crate::format::{
    PORTAL_REF_NO_NODE, PackageFile, PortalRef, RegionInfo, RegionNeighbour, RoutingPackageError,
    Section, cut_rule, to_e7,
};
use crate::region::{Seam, seam_with_owners};

/// [`ContainerMap::map_version`] written today.
pub const MAP_VERSION: u32 = 1;

const UNSET: u32 = u32::MAX;

/// [`ContainerMap::cell_e7`]: 0.01°, about 1.1 km by 0.7 km at 50° N.
pub const FOOTPRINT_CELL_E7: i32 = 100_000;

/// A container map (`*.map.json`): the containers of one dataset and the cut
/// between them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerMap {
    /// The layout ([`MAP_VERSION`]).
    pub map_version: u32,
    /// The bundle id every container takes, 32 hex digits.
    pub bundle_id: String,
    /// The dataset hash of the package the map was cut from.
    pub dataset_hash: String,
    /// The target number of edges per container.
    pub container_edges: u64,
    /// The footprint grid's cell size in 1e-7 degrees.
    pub cell_e7: i32,
    pub containers: Vec<MapContainer>,
    /// Node pairs between two containers.
    pub cut: Vec<MapCut>,
    /// Pieces of a container that touch no cut, by one OSM node each.
    pub islands: Vec<MapIsland>,
}

/// One container of a [`ContainerMap`], as the package it was cut from has
/// it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapContainer {
    /// Its region id, 32 hex digits.
    pub region_id: String,
    pub node_count: u64,
    /// Edges leaving its nodes.
    pub edge_count: u64,
    /// Its nodes' bounding box in E7: min lat, min lng, max lat, max lng.
    pub extent_e7: [i32; 4],
    /// The containers it shares node pairs with (indices).
    pub neighbours: Vec<u32>,
    /// The grid cells ([`ContainerMap::cell_e7`]) that hold its nodes, as
    /// runs `[row, first column, last column]`, rows ascending: a cell's row
    /// is `floor(lat_e7 / cell_e7)`, its column `floor(lng_e7 / cell_e7)`.
    /// What a splitter buffers by the halo to cut the container's input.
    #[serde(default)]
    pub footprint: Vec<[i32; 3]>,
}

/// A node pair of the cut: an edge joining them, named by its way and OSM
/// nodes, and the containers (indices) that own its source and its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapCut {
    pub way: i64,
    pub from: i64,
    pub to: i64,
    pub owners: [u32; 2],
}

impl MapCut {
    pub fn portal_ref(&self) -> PortalRef {
        PortalRef {
            way_id: self.way,
            from_node: self.from,
            to_node: self.to,
        }
    }
}

/// A piece of container `container` that touches no cut, by the smallest
/// OSM node id among its nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapIsland {
    pub container: u32,
    pub osm_node: i64,
}

/// What [`partition`] found besides the map.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PartitionReport {
    /// Cells of the dissection that became containers, before merging.
    pub cells: usize,
    /// Containers merged into a neighbour for being small.
    pub merged: usize,
    /// Separator and chain nodes of split cells, given to a container.
    pub filled_nodes: usize,
    /// Nodes moved to another container so that no node the compiler made
    /// (without an OSM node) is an end of a cut pair.
    pub moved_nodes: usize,
    /// Cut pairs whose edge has an end without an OSM node (none, after the
    /// moves).
    pub cut_without_osm_node: usize,
    /// Pieces that touch no cut and have no OSM node to anchor them.
    pub unanchored_pieces: usize,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N {
        return None;
    }
    let mut out = [0u8; N];
    for (at, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * at..2 * at + 2)?, 16).ok()?;
    }
    Some(out)
}

fn id(dataset_hash: &str, container_edges: u64, what: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"wayfarer container map\0");
    hasher.update(dataset_hash.as_bytes());
    hasher.update(&container_edges.to_le_bytes());
    hasher.update(what);
    hex(&hasher.finalize().as_bytes()[..16])
}

impl ContainerMap {
    /// The map's hash: blake3 of its JSON, as [`Self::to_json`] writes it.
    /// Containers cut by the map store it as their boundary hash.
    pub fn hash(&self) -> [u8; 32] {
        *blake3::hash(self.to_json().as_bytes()).as_bytes()
    }

    /// The map as JSON, one container, cut pair or island per line.
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(&ContainerMap {
            containers: Vec::new(),
            cut: Vec::new(),
            islands: Vec::new(),
            ..self.clone()
        })
        .expect("a map serializes");
        // Long lists one entry per line rather than one number per line.
        let list = |entries: Vec<String>| {
            if entries.is_empty() {
                "[]".to_string()
            } else {
                format!("[\n    {}\n  ]", entries.join(",\n    "))
            }
        };
        let containers = list(
            self.containers
                .iter()
                .map(|container| serde_json::to_string(container).expect("a container serializes"))
                .collect(),
        );
        let cut = list(
            self.cut
                .iter()
                .map(|cut| serde_json::to_string(cut).expect("a cut serializes"))
                .collect(),
        );
        let islands = list(
            self.islands
                .iter()
                .map(|island| serde_json::to_string(island).expect("an island serializes"))
                .collect(),
        );
        text = text.replace(
            "\"containers\": []",
            &format!("\"containers\": {containers}"),
        );
        text = text.replace("\"cut\": []", &format!("\"cut\": {cut}"));
        text = text.replace("\"islands\": []", &format!("\"islands\": {islands}"));
        text.push('\n');
        text
    }

    pub fn from_json(text: &str) -> Result<Self, RoutingPackageError> {
        let map: Self = serde_json::from_str(text)
            .map_err(|error| RoutingPackageError::Invalid(format!("container map: {error}")))?;
        if map.map_version != MAP_VERSION {
            return Err(RoutingPackageError::Unsupported(format!(
                "container map version {} (this build reads {MAP_VERSION})",
                map.map_version
            )));
        }
        let count = map.containers.len() as u32;
        if map.cut.iter().any(|cut| {
            cut.owners[0] >= count || cut.owners[1] >= count || cut.owners[0] == cut.owners[1]
        }) || map.islands.iter().any(|island| island.container >= count)
        {
            return Err(RoutingPackageError::Invalid(
                "container map: an owner is not one of its containers".into(),
            ));
        }
        Ok(map)
    }
}

/// `file` (format 3 with a dissection tree, nodes numbered by rank) cut into
/// containers of at most about `container_edges` edges (see the module
/// docs).
pub fn partition(
    file: &PackageFile,
    container_edges: u64,
) -> Result<(ContainerMap, PartitionReport), RoutingPackageError> {
    if !file.has_section(Section::CchCellTree) {
        return Err(RoutingPackageError::Unsupported(
            "partitioning needs a package with a dissection tree".into(),
        ));
    }
    if file.has_section(Section::NodeOwner) {
        return Err(RoutingPackageError::Unsupported(
            "the package is already a region with stubs".into(),
        ));
    }
    let container_edges = container_edges.max(1);
    let view = file.view();
    let node_count = view.node_count;
    let first_out = view.first_out;
    let edges_in =
        |from: u32, to: u32| u64::from(first_out[to as usize] - first_out[from as usize]);
    let tree = file.cell_tree();
    let root = tree.len() - 1;
    debug_assert_eq!(tree[root].parent, NO_PARENT);
    let mut children = vec![Vec::new(); tree.len()];
    for (index, entry) in tree.iter().enumerate().take(root) {
        children[entry.parent as usize].push(index);
    }
    let mut report = PartitionReport::default();
    // Cells top down: small enough or a leaf, a container; otherwise its
    // children, its chains and separator filled in below.
    let mut label = vec![UNSET; node_count];
    let mut count = 0u32;
    let mut stack = vec![root];
    while let Some(at) = stack.pop() {
        let entry = tree[at];
        if edges_in(entry.first_rank, entry.end_rank) <= container_edges || children[at].is_empty()
        {
            label[entry.first_rank as usize..entry.end_rank as usize].fill(count);
            count += 1;
            continue;
        }
        // Reversed, so cells come off the stack in rank order.
        stack.extend(children[at].iter().rev());
    }
    report.cells = count as usize;
    let graph = NodeGraph::new(first_out, view.edge_target);
    // Separators and chains: the container that reaches them first, in
    // breadth-first order from every labelled node.
    let mut queue: std::collections::VecDeque<u32> = (0..node_count as u32)
        .filter(|node| {
            label[*node as usize] != UNSET
                && graph
                    .neighbours(*node)
                    .iter()
                    .any(|next| label[*next as usize] == UNSET)
        })
        .collect();
    while let Some(node) = queue.pop_front() {
        for next in graph.neighbours(node) {
            if label[*next as usize] == UNSET {
                label[*next as usize] = label[node as usize];
                report.filled_nodes += 1;
                queue.push_back(*next);
            }
        }
    }
    // Pieces no container reaches (components left to the root's chains):
    // a container each, merged below.
    for start in 0..node_count as u32 {
        if label[start as usize] != UNSET {
            continue;
        }
        label[start as usize] = count;
        let mut piece = vec![start];
        while let Some(node) = piece.pop() {
            for next in graph.neighbours(node) {
                if label[*next as usize] == UNSET {
                    label[*next as usize] = count;
                    piece.push(*next);
                }
            }
        }
        count += 1;
    }
    // A node the compiler made (no OSM node) can't name a cut pair that
    // another input finds again, so it never sits on the cut: it and every
    // node it joins go to one container, the one most of them are in.
    let synthetic = |node: u32| view.osm_node_id(node).is_none();
    let mut group: Vec<u32> = (0..node_count as u32).collect();
    fn find(group: &mut [u32], mut node: u32) -> u32 {
        while group[node as usize] != node {
            group[node as usize] = group[group[node as usize] as usize];
            node = group[node as usize];
        }
        node
    }
    let mut glued = false;
    for node in 0..node_count as u32 {
        if !synthetic(node) {
            continue;
        }
        for next in graph.neighbours(node) {
            let (a, b) = (find(&mut group, node), find(&mut group, *next));
            if a != b {
                group[a.max(b) as usize] = a.min(b);
                glued = true;
            }
        }
    }
    if glued {
        let mut members = Vec::new();
        for node in 0..node_count as u32 {
            let root = find(&mut group, node);
            if root != node {
                members.push((root, node));
                members.push((root, root));
            }
        }
        members.sort_unstable();
        members.dedup();
        for chunk in members.chunk_by(|a, b| a.0 == b.0) {
            let mut counts: FxHashMap<u32, u32> = FxHashMap::default();
            for (_, node) in chunk {
                *counts.entry(label[*node as usize]).or_default() += 1;
            }
            if counts.len() < 2 {
                continue;
            }
            let winner = counts
                .iter()
                .max_by_key(|(label, count)| (**count, std::cmp::Reverse(**label)))
                .map(|(label, _)| *label)
                .expect("a vote");
            for (_, node) in chunk {
                if label[*node as usize] != winner {
                    label[*node as usize] = winner;
                    report.moved_nodes += 1;
                }
            }
        }
    }
    // Sizes, extents and shared pairs per container.
    let count = count as usize;
    let mut size = vec![0u64; count];
    let mut extent: Vec<Option<[i32; 4]>> = vec![None; count];
    let mut shared: Vec<FxHashMap<u32, u64>> = vec![FxHashMap::default(); count];
    for node in 0..node_count as u32 {
        let own = label[node as usize];
        size[own as usize] += edges_in(node, node + 1);
        let (lat, lng) = view.node_lat_lng(node);
        let (lat, lng) = (to_e7(lat), to_e7(lng));
        let box_ = &mut extent[own as usize];
        *box_ = Some(match *box_ {
            None => [lat, lng, lat, lng],
            Some([a, b, c, d]) => [a.min(lat), b.min(lng), c.max(lat), d.max(lng)],
        });
        for next in graph.neighbours(node) {
            let other = label[*next as usize];
            if other != own {
                *shared[own as usize].entry(other).or_default() += 1;
            }
        }
    }
    // Merge containers below a quarter of the target, smallest first, into
    // the neighbour they share the most pairs with (an isolated one into the
    // nearest by extent).
    let mut merged_into: Vec<u32> = (0..count as u32).collect();
    let mut alive = count;
    let is_small = |size: u64| size * 4 < container_edges;
    let mut big: Vec<usize> = (0..count).filter(|at| !is_small(size[*at])).collect();
    let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, usize)>> = (0..count)
        .filter(|at| is_small(size[*at]))
        .map(|at| std::cmp::Reverse((size[at], at)))
        .collect();
    while let Some(std::cmp::Reverse((popped, small))) = heap.pop() {
        if merged_into[small] != small as u32 || popped != size[small] {
            continue;
        }
        if alive == 1 {
            break;
        }
        let target = shared[small]
            .iter()
            .max_by_key(|(other, pairs)| (**pairs, std::cmp::Reverse(**other)))
            .map(|(other, _)| *other as usize)
            .unwrap_or_else(|| {
                let [a, b, c, d] = extent[small].unwrap_or_default();
                let (lat, lng) = ((a as i64 + c as i64) / 2, (b as i64 + d as i64) / 2);
                let gap = |box_: [i32; 4]| {
                    let dy = (box_[0] as i64 - lat).max(lat - box_[2] as i64).max(0);
                    let dx = (box_[1] as i64 - lng).max(lng - box_[3] as i64).max(0);
                    dy.max(dx)
                };
                // The big containers when there are any: thousands of
                // small pieces merge this way.
                let nearest = |candidates: &mut dyn Iterator<Item = usize>| {
                    candidates
                        .filter(|at| *at != small && merged_into[*at] == *at as u32)
                        .min_by_key(|at| (gap(extent[*at].unwrap_or_default()), *at))
                };
                nearest(&mut big.iter().copied())
                    .or_else(|| nearest(&mut (0..count)))
                    .expect("another container")
            });
        merged_into[small] = target as u32;
        alive -= 1;
        report.merged += 1;
        size[target] += size[small];
        extent[target] = match (extent[target], extent[small]) {
            (Some([a, b, c, d]), Some([e, f, g, h])) => {
                Some([a.min(e), b.min(f), c.max(g), d.max(h)])
            }
            (box_, None) | (None, box_) => box_,
        };
        let moved = std::mem::take(&mut shared[small]);
        for (other, pairs) in moved {
            let other = other as usize;
            shared[other].remove(&(small as u32));
            if other == target {
                continue;
            }
            *shared[target].entry(other as u32).or_default() += pairs;
            *shared[other].entry(target as u32).or_default() += pairs;
        }
        shared[target].remove(&(small as u32));
        if is_small(size[target]) {
            heap.push(std::cmp::Reverse((size[target], target)));
        } else if is_small(size[target] - size[small]) {
            big.push(target);
        }
    }
    // Final labels, numbered by each container's smallest node.
    let resolve = |mut at: u32| {
        while merged_into[at as usize] != at {
            at = merged_into[at as usize];
        }
        at
    };
    let mut number = vec![UNSET; count];
    let mut next = 0u32;
    for own in &mut label {
        let at = resolve(*own);
        if number[at as usize] == UNSET {
            number[at as usize] = next;
            next += 1;
        }
        *own = number[at as usize];
    }
    let count = next as usize;
    let dataset_hash = file.dataset_hash().to_string();
    let mut containers: Vec<MapContainer> = (0..count)
        .map(|at| MapContainer {
            region_id: id(
                &dataset_hash,
                container_edges,
                format!("container {at}").as_bytes(),
            ),
            node_count: 0,
            edge_count: 0,
            extent_e7: [0; 4],
            neighbours: Vec::new(),
            footprint: Vec::new(),
        })
        .collect();
    let mut extents: Vec<Option<[i32; 4]>> = vec![None; count];
    for node in 0..node_count as u32 {
        let own = label[node as usize] as usize;
        containers[own].node_count += 1;
        containers[own].edge_count += edges_in(node, node + 1);
        let (lat, lng) = view.node_lat_lng(node);
        let (lat, lng) = (to_e7(lat), to_e7(lng));
        extents[own] = Some(match extents[own] {
            None => [lat, lng, lat, lng],
            Some([a, b, c, d]) => [a.min(lat), b.min(lng), c.max(lat), d.max(lng)],
        });
    }
    for (container, box_) in containers.iter_mut().zip(extents) {
        container.extent_e7 = box_.unwrap_or_default();
    }
    let mut cells: Vec<(u32, i32, i32)> = (0..node_count as u32)
        .map(|node| {
            let (lat, lng) = view.node_lat_lng(node);
            (
                label[node as usize],
                to_e7(lat).div_euclid(FOOTPRINT_CELL_E7),
                to_e7(lng).div_euclid(FOOTPRINT_CELL_E7),
            )
        })
        .collect();
    cells.sort_unstable();
    cells.dedup();
    for (own, row, column) in cells {
        let runs = &mut containers[own as usize].footprint;
        match runs.last_mut() {
            Some(run) if run[0] == row && run[2] + 1 == column => run[2] = column,
            _ => runs.push([row, column, column]),
        }
    }
    // The cut: one entry per node pair, by its first edge in edge order.
    let mut pairs = FxHashSet::default();
    let mut cut = Vec::new();
    let mut neighbours = vec![FxHashSet::default(); count];
    for edge in 0..view.edge_count {
        let (source, target) = (view.edge_source(edge), view.edge_target[edge]);
        let owners = [label[source as usize], label[target as usize]];
        if owners[0] == owners[1] || !pairs.insert((source.min(target), source.max(target))) {
            continue;
        }
        neighbours[owners[0] as usize].insert(owners[1]);
        neighbours[owners[1] as usize].insert(owners[0]);
        let reference = view.portal_ref_of_edge(edge);
        if reference.from_node == PORTAL_REF_NO_NODE || reference.to_node == PORTAL_REF_NO_NODE {
            report.cut_without_osm_node += 1;
        }
        cut.push(MapCut {
            way: reference.way_id,
            from: reference.from_node,
            to: reference.to_node,
            owners,
        });
    }
    for (container, set) in containers.iter_mut().zip(neighbours) {
        container.neighbours = set.into_iter().collect();
        container.neighbours.sort_unstable();
    }
    // Pieces (connected within one container) that touch no cut: anchored
    // by their smallest OSM node.
    let mut seen = vec![false; node_count];
    let mut islands = Vec::new();
    for start in 0..node_count as u32 {
        if seen[start as usize] {
            continue;
        }
        let own = label[start as usize];
        seen[start as usize] = true;
        let mut piece = vec![start];
        let (mut touches_cut, mut anchor) = (false, None::<i64>);
        while let Some(node) = piece.pop() {
            if let Some(osm) = view.osm_node_id(node) {
                anchor = Some(anchor.map_or(osm, |anchor| anchor.min(osm)));
            }
            for next in graph.neighbours(node) {
                if label[*next as usize] != own {
                    touches_cut = true;
                } else if !seen[*next as usize] {
                    seen[*next as usize] = true;
                    piece.push(*next);
                }
            }
        }
        if touches_cut {
            continue;
        }
        match anchor {
            Some(osm_node) => islands.push(MapIsland {
                container: own,
                osm_node,
            }),
            None => report.unanchored_pieces += 1,
        }
    }
    let map = ContainerMap {
        map_version: MAP_VERSION,
        bundle_id: id(&dataset_hash, container_edges, b"bundle"),
        dataset_hash,
        container_edges,
        cell_e7: FOOTPRINT_CELL_E7,
        containers,
        cut,
        islands,
    };
    Ok((map, report))
}

/// What [`map_seam`] found besides the sections.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MapCutReport {
    pub owned_count: usize,
    pub stub_count: usize,
    /// Stubs no cut or island reaches (pieces of the input beyond the
    /// container that the clip cut off from the cut).
    pub unlabelled_count: usize,
    /// Cut pairs found in the package, and the ones it holds no edge for
    /// (none of them the container's own).
    pub cut_resolved: usize,
    pub cut_unresolved: usize,
    pub neighbour_count: usize,
    /// Nodes two other containers reach (near the input's edge, where its
    /// clip changed the graph); they keep the first.
    pub foreign_conflicts: usize,
}

/// The region sections of `file` (a compile of an input that holds
/// container `container` of `map` whole) as that container: see the module
/// docs. `halo_m` is recorded only. Fails when the package holds no edge
/// for one of the container's own cut pairs, or when a node is reached from
/// the container and another (the map doesn't fit the input).
pub fn map_seam(
    file: &PackageFile,
    map: &ContainerMap,
    container: usize,
    halo_m: u32,
) -> Result<(Seam, MapCutReport), RoutingPackageError> {
    let unsupported = |message: String| RoutingPackageError::Unsupported(message);
    let base = *file
        .region_info()
        .ok_or_else(|| unsupported("a container cut needs a format-3 package".into()))?;
    if file.has_section(Section::NodeOwner) {
        return Err(unsupported(
            "the package is already a region with stubs".into(),
        ));
    }
    let entry = map.containers.get(container).ok_or_else(|| {
        unsupported(format!(
            "the map has {} containers, not {}",
            map.containers.len(),
            container + 1
        ))
    })?;
    let invalid_id = || RoutingPackageError::Invalid("container map: a malformed id".into());
    let region_id = unhex::<16>(&entry.region_id).ok_or_else(invalid_id)?;
    let bundle_id = unhex::<16>(&map.bundle_id).ok_or_else(invalid_id)?;
    let view = file.view();
    let node_count = view.node_count;
    let mut label = vec![UNSET; node_count];
    let mut report = MapCutReport::default();
    let ours = container as u32;
    // Two containers reaching one node: an error when one is this
    // container; between two others (where the input's clip changed the
    // graph near its edge), the first label stays and only the stubs'
    // owners there are unsure.
    let conflict = |node: u32, first: u32, second: u32| {
        if first != ours && second != ours {
            return None;
        }
        Some(unsupported(format!(
            "the container map doesn't fit the input: node {node} (OSM {:?}) is reached from \
             containers {first} and {second}",
            view.osm_node_id(node)
        )))
    };
    let mut blocked = FxHashSet::default();
    let mut missing_own = 0usize;
    for cut in &map.cut {
        let edges = view.edges_of_portal_ref(cut.portal_ref());
        if edges.is_empty() {
            report.cut_unresolved += 1;
            if cut.owners.contains(&(container as u32)) {
                missing_own += 1;
            }
            continue;
        }
        report.cut_resolved += 1;
        for edge in edges {
            let ends = [
                view.edge_source(edge as usize),
                view.edge_target[edge as usize],
            ];
            for (node, owner) in ends.into_iter().zip(cut.owners) {
                match label[node as usize] {
                    UNSET => label[node as usize] = owner,
                    other if other != owner => match conflict(node, other, owner) {
                        Some(error) => return Err(error),
                        None => report.foreign_conflicts += 1,
                    },
                    _ => {}
                }
            }
            blocked.insert((ends[0].min(ends[1]), ends[0].max(ends[1])));
        }
    }
    if missing_own > 0 {
        return Err(unsupported(format!(
            "the input lacks {missing_own} of the container's cut pairs: it must hold the \
             container whole"
        )));
    }
    for island in &map.islands {
        for node in view.nodes_with_osm_id(island.osm_node) {
            match label[*node as usize] {
                UNSET => label[*node as usize] = island.container,
                other if other != island.container => {
                    match conflict(*node, other, island.container) {
                        Some(error) => return Err(error),
                        None => report.foreign_conflicts += 1,
                    }
                }
                _ => {}
            }
        }
    }
    // Every other node: the label of the nodes it reaches without crossing
    // the cut.
    let graph = NodeGraph::new(view.first_out, view.edge_target);
    let mut queue: Vec<u32> = (0..node_count as u32)
        .filter(|node| label[*node as usize] != UNSET)
        .collect();
    while let Some(node) = queue.pop() {
        let own = label[node as usize];
        for next in graph.neighbours(node) {
            if blocked.contains(&(node.min(*next), node.max(*next))) {
                continue;
            }
            match label[*next as usize] {
                UNSET => {
                    label[*next as usize] = own;
                    queue.push(*next);
                }
                other if other != own => match conflict(*next, other, own) {
                    Some(error) => return Err(error),
                    None => report.foreign_conflicts += 1,
                },
                _ => {}
            }
        }
    }
    let container = ours;
    // Neighbours: the owners of the stubs portal edges reach, in map order.
    let mut neighbour_labels = Vec::new();
    for edge in 0..view.edge_count {
        let ends = [
            label[view.edge_source(edge) as usize],
            label[view.edge_target[edge] as usize],
        ];
        if (ends[0] == container) != (ends[1] == container) {
            neighbour_labels.push(if ends[0] == container {
                ends[1]
            } else {
                ends[0]
            });
        }
    }
    neighbour_labels.sort_unstable();
    neighbour_labels.dedup();
    debug_assert!(
        !neighbour_labels.contains(&UNSET),
        "portal stubs are labelled"
    );
    let neighbour_index: FxHashMap<u32, u16> = neighbour_labels
        .iter()
        .enumerate()
        .map(|(index, label)| (*label, index as u16))
        .collect();
    let owner: Vec<Option<u16>> = label
        .iter()
        .map(|label| {
            if *label == container {
                report.owned_count += 1;
                None
            } else {
                report.stub_count += 1;
                if *label == UNSET {
                    report.unlabelled_count += 1;
                }
                // Unlabelled stubs join no portal edge; any index will do.
                Some(neighbour_index.get(label).copied().unwrap_or(0))
            }
        })
        .collect();
    let neighbours = neighbour_labels
        .iter()
        .map(|label| {
            unhex::<16>(&map.containers[*label as usize].region_id)
                .map(|region_id| RegionNeighbour {
                    region_id,
                    ..RegionNeighbour::default()
                })
                .ok_or_else(invalid_id)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if neighbours.is_empty() {
        return Err(unsupported(
            "the container has no neighbour in this input: a map of one container cuts nothing"
                .into(),
        ));
    }
    report.neighbour_count = neighbours.len();
    let region = RegionInfo {
        region_id,
        bundle_id,
        boundary_hash: map.hash(),
        halo_m,
        cut_rule: cut_rule::CONTAINER_MAP,
        cut_param: container,
        ..base
    };
    Ok((seam_with_owners(&view, region, &owner, neighbours), report))
}

/// `file` cut as container `container` of `map`: the bytes of the package
/// with the container's region sections ([`map_seam`],
/// [`crate::region::with_seam`]).
pub fn map_package(
    file: &PackageFile,
    map: &ContainerMap,
    container: usize,
    halo_m: u32,
) -> Result<(Vec<u8>, Seam, MapCutReport), RoutingPackageError> {
    let (seam, report) = map_seam(file, map, container, halo_m)?;
    let bytes = crate::region::with_seam(file.storage.bytes(), &seam)?;
    Ok((bytes, seam, report))
}
